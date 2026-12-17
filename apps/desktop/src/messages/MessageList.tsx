import { Component, useContext, useEffect, useLayoutEffect, useRef, useState, memo, useMemo, type CSSProperties, type ReactNode, type RefCallback, type WheelEvent } from "react";
import { type OneTimeCodeTarget } from "@peppy/desktop-ui/bridge-contracts";
import { attachmentStorageRemovalText, Check, CheckCheck, Clock, ContactAvatar, FileText, History, Image, Loader2, Modal, Info, MessageSquare, MessageSquarePlus, ShieldAlert, Smartphone, TriangleAlert, X, type Attachment, conversationAvatar, formatPhoneNumber, formatDateTime, isoDateTime, incomingToneSeed, toneStyle } from "@peppy/desktop-ui";
import { bridge, type AttachmentView, type ConversationView, type MessageStatus, type MessageView, type PublicCopy, type ContactResolutionMap } from "../bridge/bridge";
import { fileSize } from "../fileSize";
import { formatCopy } from "../generated/peppyCopy";
import { NetworkPlaceholder } from "../conversation/NetworkPlaceholder";
import { MediaGrid } from "../media/MediaGrid";
import { MediaCaption } from "../media/MediaCaption";
import { MediaTile } from "../media/MediaTile";
import { expiryText } from "../media/publicCopyExpiry";
import { originalPending } from "../media/mediaState";
import { InlineMedia } from "../media/InlineMedia";
import { MessageText } from "../message-links";
import { groupMessages } from "../media/grouping";
import { type DetachedHistory } from "../search/detachedHistory";
import { RcsMessageMeta } from "../rcs/RcsMessageMeta";
import { SEND_RECOVERY_REASON, SEND_RECOVERY_STATUS, SendAgainStoreContext, SendRecoveryNotice } from "./SendAgain";
import { registerResendRows, resendChains, type ResendChain } from "./resendChains";
import { canRetryRcsDownload, rcsAttachmentIndex, rcsDirection, rcsOutcomeStatus, rcsPlaceholderState } from "../rcs/rcsMediaState";
import { RcsAttachmentSlot } from "../rcs/RcsAttachmentSlot";
import { RcsMediaFileRow } from "../rcs/RcsMediaPlaceholder";
import { TypingRow, type TypingRowData } from "../typing/TypingIndicator";
import { peppyCopy } from "../generated/peppyCopy";
import { GroupNotice } from "../group/GroupNotice";
import { groupNoticeItems } from "../group/groupNotices";
import { interleaveGroupNotices } from "../group/groupTimeline";
import { senderLabel, senderRunEdges } from "../sender/attribution";
import { consolidateBurstMeta, type BurstTimelineEntry, type ConsolidatableStatus } from "../conversation/timestamp-bursts";
import { ReplyContext } from "../replies/ReplyContext";
import { replyLineExcerpt } from "../replies/replyTarget";
import { linkReactions, mergeReactions, NO_REACTIONS, ownTextChipKey, ReactionAnnouncer, ReactionBadges, ReactionNotice, useSeenBadges, type ActorName, type MergedReactionBadge, type OwnChipState, type ReactionNoticeInfo, type SeenReactionLedger } from "../reactions";
import { type Announcement, isReactionEligible, MessageReactionLayer, type MessagePluginActions, nativeSelection, REACTION_HINT_IDS, replyAvailable } from "../reactions/ReactionLayer";
import { pickAnnouncement, REFUSAL_COPY, requestAnnouncement, type RequestSnapshot, UNREACHABLE_COPY } from "../reactions/announcements";
import type { ReactionSubmitView } from "@peppy/desktop-ui/bridge-contracts";
import { PendingReactionStore, usePendingReactions } from "../reactions/usePendingReactions";
import { useReactionTarget } from "../reactions/useReactionTarget";
import { useRovingMessages } from "../reactions/useRovingMessages";
import { OneTimeCodeButton } from "../one-time-code/OneTimeCodeButton";
import { CancelSendControl, SendCancellationNotice, SendCancellationPending } from "./CancelSendControl";
import { type DraftContent } from "../drafts/DraftStore";

type LocalCancellationState = "requested" | "too-late" | "unknown" | "failed";
type CancellationState = NonNullable<MessageView["sendCancellation"]>["state"];

export type PendingSend = {
  id: string;
  conversationId: string;
  content: DraftContent;
  createdAt: number;
  baselineSelfIds: ReadonlySet<string>;
};

const EMPTY_BURST = { hiddenTimeIds: new Set<string>(), hiddenStatusIds: new Set<string>(), burstEndIds: new Set<string>() };
const EMPTY_SENDER_EDGES = new Map<string, { start: boolean; end: boolean }>();

export function cancellationDisplayState(authoritative: CancellationState | undefined, local: LocalCancellationState | undefined): CancellationState | LocalCancellationState | undefined {
  if (local === "too-late" || local === "unknown" || (local === "failed" && authoritative !== "requested")) return local;
  return authoritative && authoritative !== "none" ? authoritative : local;
}

export type FocusIntent = {
  origin: HTMLElement;
  userMovedFocus: boolean;
  dispose(): void;
};

export function watchFocusIntent(origin: HTMLElement | null): FocusIntent | undefined {
  if (!origin) return;
  const intent: FocusIntent = {
    origin,
    userMovedFocus: false,
    dispose: () => {
      document.removeEventListener("focusin", watchFocus);
      document.removeEventListener("pointerdown", watchPointer);
    },
  };
  function watchFocus(event: FocusEvent) {
    if (event.target instanceof HTMLElement && event.target !== document.body && event.target !== intent.origin)
      intent.userMovedFocus = true;
  }
  function watchPointer(event: PointerEvent) {
    if (!(event.target instanceof Node) || !intent.origin.contains(event.target)) intent.userMovedFocus = true;
  }
  document.addEventListener("focusin", watchFocus);
  document.addEventListener("pointerdown", watchPointer);
  return intent;
}

/**
 * Display-only names for phone addresses. Stored conversation names, addresses and draft
 * recipient IDs are never changed; unresolved or ambiguous numbers show as formatted numbers.
 */
export function displayAddressName(address: string, resolution: ContactResolutionMap): string {
  return resolution[address]?.displayName ?? formatPhoneNumber(address);
}

export const STATUS_LABEL: Record<MessageStatus, string> = {
  "queued-local": "Queued locally",
  "server-accepted": "Server accepted",
  "gateway-persisted": "Received by phone",
  preparing: "Preparing",
  submitted: "Submitted",
  sent: "Sent",
  "delivery-confirmed": "Delivery confirmed",
  "failed-before-submit": "Failed before submit",
  "failed-confirmed": "Failed",
  unknown: "Unknown delivery state — not retried",
  read: "Read",
};

const TIMELESS_OUTGOING_STATUSES = new Set<MessageStatus>(["queued-local", "server-accepted"]);

type MessageTime = {
  readTimeFallback?: NonNullable<MessageView["timeFallback"]>["kind"];
  readTimeUnavailable?: boolean;
  displayedTime?: string;
  deliveryTimeFallback?: boolean;
  deliveryTimeUnavailable?: boolean;
};

function messageTime(message: MessageView): MessageTime {
  if (message.status === "delivery-confirmed") {
    if (isoDateTime(message.statusAt)) return { displayedTime: message.statusAt };
    if (isoDateTime(message.timestamp)) return { displayedTime: message.timestamp, deliveryTimeFallback: true };
    return { deliveryTimeUnavailable: true };
  }

  if (message.sender === "other" || !message.status) return { displayedTime: message.timestamp };
  if (message.transport === "rcs" && message.status === "read") {
    if (isoDateTime(message.statusAt)) return { displayedTime: message.statusAt };
    if (message.timeFallback && isoDateTime(message.timeFallback.at)) return { displayedTime: message.timeFallback.at, readTimeFallback: message.timeFallback.kind };
    if (isoDateTime(message.timestamp)) return { displayedTime: message.timestamp, readTimeFallback: "sent" };
    return { readTimeUnavailable: true };
  }
  if (message.status === "sent") {
    if (isoDateTime(message.statusAt)) return { displayedTime: message.statusAt };
    if (isoDateTime(message.timestamp)) return { displayedTime: message.timestamp };
    return {};
  }
  return { displayedTime: TIMELESS_OUTGOING_STATUSES.has(message.status) ? undefined : message.statusAt };
}

function attachmentState(file: AttachmentView): string {
  if (file.state === "failed")
    return `Failed${file.error ? `: ${file.error}` : ""}`;
  return file.state === "uploading"
    ? "Uploading…"
    : file.state.charAt(0).toUpperCase() + file.state.slice(1);
}

function videoAspectRatio(mediaMeta: AttachmentView["mediaMeta"]): string | undefined {
  const width = mediaMeta?.width;
  const height = mediaMeta?.height;
  return typeof width === "number" && Number.isFinite(width) && width > 0
    && typeof height === "number" && Number.isFinite(height) && height > 0
    ? `${width} / ${height}`
    : undefined;
}

export type RowRegistry = (id: string, row: HTMLElement | null) => void;

function messageMetaFacts(source: MessageView, resend?: ResendChain, storeSentAgain?: string) {
  const message = rcsOutcomeStatus(source);
  const { displayedTime, deliveryTimeFallback, deliveryTimeUnavailable, readTimeFallback, readTimeUnavailable } = messageTime(message);
  const formattedTime = formatDateTime(displayedTime);
  const isoTime = isoDateTime(displayedTime);
  const validTime = Boolean(formattedTime && isoTime);
  const deliveryConfirmed = message.status === "delivery-confirmed";
  const rcsMessage = message.transport === "rcs";
  const read = rcsMessage && message.status === "read";
  const phoneHistory = !rcsMessage && message.sender === "self" && !message.status && Boolean(formattedTime);
  const compactStatus = Boolean(message.status && ["gateway-persisted", "preparing", "submitted", "sent"].includes(message.status));
  const recovery = message.sendRecovery;
  const resolvedSentAgain = message.sentAgain?.messageId ?? recovery?.sentAgain?.messageId ?? storeSentAgain;
  const statusLabel = recovery ? SEND_RECOVERY_STATUS[recovery.kind].label : message.status ? STATUS_LABEL[message.status] : undefined;
  const hasRcsMediaIssues = rcsMessage && (message.attachments.some((attachment) => ["not_sent", "send_failed", "outcome_unknown", "members_changed"].includes(attachment.rcsSendStatus ?? "")) || message.attachments.filter((attachment) => canRetryRcsDownload(attachment.rcsState)).length >= 2);
  const canConsolidate = !recovery && !resolvedSentAgain && !resend && !message.groupHint && !hasRcsMediaIssues;
  const consolidatableStatus: ConsolidatableStatus | undefined = !canConsolidate ? undefined
    : read ? readTimeFallback || readTimeUnavailable ? "read-fallback" : "read" : deliveryConfirmed ? "delivery-confirmed" : message.status === "sent" && validTime ? "sent" : phoneHistory ? "phone-history" : undefined;
  const readClause = readTimeFallback && {
    sent: "sent time shown because read time is unavailable",
    delivered: "delivery time shown because read time is unavailable",
    "received-by-phone": "time received by phone shown because read time is unavailable",
  }[readTimeFallback];
  const readLabel = (timeVisible: boolean) => readClause
    ? timeVisible ? `Read; ${readClause}` : "Read; read time unavailable"
    : readTimeUnavailable ? "Read; time unavailable" : STATUS_LABEL.read;
  const readSrDetail = (timeVisible: boolean) => readClause
    ? timeVisible ? `, ${readClause}` : ", read time unavailable"
    : readTimeUnavailable ? ", time unavailable" : undefined;
  const deliveryLabel = (hideTime: boolean) => deliveryTimeFallback
    ? hideTime ? "Delivery confirmed; delivery time unavailable" : "Delivery confirmed; sent time shown because delivery time is unavailable"
    : deliveryTimeUnavailable ? "Delivery confirmed; time unavailable" : "Delivery confirmed";
  const consolidatableLabel = (hideTime: boolean): string | undefined => {
    switch (consolidatableStatus) {
      case "sent": return STATUS_LABEL.sent;
      case "delivery-confirmed": return deliveryLabel(hideTime);
      case "read": return STATUS_LABEL.read;
      // Any fallback time is visible on this row or in the hover title, so the status title always explains it.
      case "read-fallback": return readLabel(true);
      case "phone-history": return "From phone history";
      default: return undefined;
    }
  };
  return { message, formattedTime, isoTime, validTime, deliveryConfirmed, rcsMessage, read, phoneHistory, compactStatus, recovery, resolvedSentAgain, statusLabel, hasRcsMediaIssues, consolidatableStatus, deliveryLabel, readLabel, readSrDetail, consolidatableLabel };
}

export function MessageMeta({ message: source, hideTime = false, hideStatus = false, onEditResend, onCreateAgain, resend }: { message: MessageView; hideTime?: boolean; hideStatus?: boolean; onEditResend?(): void; onCreateAgain?(): void; resend?: ResendChain }) {
  const [dialog, setDialog] = useState<"details" | "history">();
  const detailsOpener = useRef<HTMLButtonElement>(null);
  const historyOpener = useRef<HTMLButtonElement>(null);
  const store = useContext(SendAgainStoreContext);
  useLayoutEffect(() => {
    if (resend?.attempts.slice(0, -1).some((attempt) => store?.consumeDoneFocus(attempt.id))) historyOpener.current?.focus();
  }, [resend, store]);
  const facts = messageMetaFacts(source, resend, store?.sentAgainFor(source.id));
  const { message, formattedTime, isoTime, deliveryConfirmed, rcsMessage, read, recovery, statusLabel } = facts;
  const statusHidden = hideStatus && facts.consolidatableStatus !== undefined;
  const showTime = facts.validTime && !hideTime;
  const statusIcon = message.status === "sent" ? <Check size={10} aria-hidden /> : message.status === "read" ? <CheckCheck size={10} aria-hidden /> : <Clock size={10} aria-hidden />;
  const showTextStatus = !read && !deliveryConfirmed && Boolean(statusLabel) && (Boolean(recovery) || !facts.compactStatus || !facts.validTime);
  const showCompactStatus = !deliveryConfirmed && !recovery && Boolean(facts.compactStatus && facts.validTime) && !(statusHidden && facts.consolidatableStatus === "sent");
  const showDeliveryIcon = deliveryConfirmed && !(statusHidden && facts.consolidatableStatus === "delivery-confirmed");
  const showReadStatus = read && !statusHidden;
  const showPhoneHistory = facts.phoneHistory && !(statusHidden && facts.consolidatableStatus === "phone-history");
  if (!showTextStatus && !showTime && !showCompactStatus && !showDeliveryIcon && !showPhoneHistory && !showReadStatus && !message.groupHint && !facts.hasRcsMediaIssues && !recovery && !facts.resolvedSentAgain && !resend) return null;
  const historyButton = resend && <button ref={historyOpener} type="button" className={`message-meta-action ${deliveryConfirmed ? "message-meta-delivered-action" : "message-meta-text-action"}`} id={`message-send-history-${message.id}`} aria-haspopup="dialog" aria-label={formatCopy(deliveryConfirmed ? peppyCopy.message_send_history_delivered_label : peppyCopy.message_send_history_label, String(resend.attempts.length))} title={deliveryConfirmed ? "Delivery confirmed" : undefined} onClick={() => setDialog("history")}>{deliveryConfirmed ? <CheckCheck size={10} aria-hidden /> : <><History size={12} aria-hidden />{peppyCopy.message_send_history_action}</>}</button>;
  const closeDialog = () => setDialog(undefined);
  return <div className="message-meta" data-message-meta={message.id} data-status={message.status} aria-live={rcsMessage ? "off" : undefined}>
    {resend && deliveryConfirmed ? historyButton : <>
    {showTextStatus && <span className="message-meta-status" data-recovery-tone={recovery ? SEND_RECOVERY_STATUS[recovery.kind].tone : undefined}>{recovery ? (recovery.kind === "not-sent" ? <X size={10} aria-hidden /> : <TriangleAlert size={10} aria-hidden />) : ["failed-before-submit", "failed-confirmed"].includes(message.status!) ? <X size={10} aria-hidden /> : message.status === "unknown" ? <TriangleAlert size={10} aria-hidden /> : statusIcon}{statusLabel}</span>}
    {recovery && <button ref={detailsOpener} type="button" className="message-meta-action" id={`message-send-details-${message.id}`} aria-haspopup="dialog" aria-label={formatCopy(peppyCopy.message_send_details_label, statusLabel ?? "")} onClick={() => setDialog("details")}><Info size={12} aria-hidden /></button>}
    {!recovery && !resend && showTextStatus && showTime && <span className="message-meta-separator" aria-hidden>·</span>}
    {showTime && <time dateTime={isoTime}>{formattedTime}</time>}
    {showReadStatus && <RcsMessageMeta messageId={message.id} status={message.status} statusLabel={STATUS_LABEL[message.status!]} readTitle={facts.readLabel(showTime)} readSrDetail={facts.readSrDetail(showTime)} groupHint={message.groupHint} attachments={message.attachments} />}
    {showCompactStatus && <span className="message-meta-status" role="img" aria-label={statusLabel} title={statusLabel}>{statusIcon}</span>}
    {showDeliveryIcon && <span className="message-meta-status" role="img" aria-label={facts.deliveryLabel(hideTime)} title={facts.deliveryLabel(hideTime)}><CheckCheck size={10} aria-hidden /></span>}
    {showPhoneHistory && <span className="message-meta-status" role="img" aria-label="From phone history" title="From phone history" data-message-phone-icon={message.id}><Smartphone size={10} aria-hidden /></span>}
    {(rcsMessage || message.groupHint) && !read && <RcsMessageMeta messageId={message.id} status={message.status} rcsReported={message.rcsReported} statusLabel={message.status ? STATUS_LABEL[message.status] : ""} groupHint={message.groupHint} onEditResend={onEditResend} onCreateAgain={onCreateAgain} attachments={message.attachments} />}
    {resend && <><span className="message-sent-again-fact">{peppyCopy.message_send_again_sent}</span>{historyButton}</>}
    {(recovery || facts.resolvedSentAgain) && <SendRecoveryNotice message={message} />}
    {resend && resend.earlierRisk !== "none" && <span className="message-resend-warning"><TriangleAlert size={12} aria-hidden />{resend.earlierRisk === "sent" ? peppyCopy.message_send_earlier_was_sent : peppyCopy.message_send_earlier_may_have_sent}</span>}
    </>}
    {dialog === "details" && recovery && <Modal id={`send-details-${message.id}`} title={statusLabel} opener={detailsOpener} onDismiss={closeDialog} actions={<button type="button" className="secondary-button" onClick={closeDialog}>{peppyCopy.message_send_history_close}</button>}><p>{SEND_RECOVERY_REASON[recovery.kind]}</p></Modal>}
    {dialog === "history" && resend && <Modal id={`send-history-${message.id}`} title={peppyCopy.message_send_history_title} opener={historyOpener} onDismiss={closeDialog} actions={<button type="button" className="secondary-button" onClick={closeDialog}>{peppyCopy.message_send_history_close}</button>}><ul className="message-send-history" data-send-history-list={message.id}>{[...resend.attempts].reverse().map((attempt, index) => {
      const attemptTime = messageTime(attempt);
      const time = attemptTime.readTimeFallback ? undefined : attemptTime.displayedTime;
      const label = attempt.sendRecovery ? SEND_RECOVERY_STATUS[attempt.sendRecovery.kind].label : attempt.status ? STATUS_LABEL[attempt.status] : undefined;
      const tone = attempt.sendRecovery ? SEND_RECOVERY_STATUS[attempt.sendRecovery.kind].tone : attempt.status === "failed-before-submit" || attempt.status === "failed-confirmed" ? "error" : attempt.status === "unknown" ? "warning" : undefined;
      const icon = tone === "error" ? <X size={10} aria-hidden /> : tone === "warning" ? <TriangleAlert size={10} aria-hidden /> : attempt.status === "delivery-confirmed" || attempt.status === "read" ? <CheckCheck size={10} aria-hidden /> : attempt.status === "sent" ? <Check size={10} aria-hidden /> : <Clock size={10} aria-hidden />;
      return <li key={attempt.id} data-send-attempt={attempt.id}><div className="message-history-heading"><strong>{index === 0 ? peppyCopy.message_send_history_latest : formatCopy(peppyCopy.message_send_history_attempt, String(resend.attempts.length - index))}</strong>{formatDateTime(time) && <time dateTime={isoDateTime(time)}>{formatDateTime(time)}</time>}</div>{label && <span className="message-meta-status" data-recovery-tone={tone}>{icon}{label}</span>}{attempt.sendRecovery && <p>{SEND_RECOVERY_REASON[attempt.sendRecovery.kind]}</p>}</li>;
    })}</ul></Modal>}
  </div>;
}

function RcsAttachmentStatus({ attachment, visible }: { attachment: AttachmentView; visible: boolean }) {
  if (!visible || !attachment.rcsSendStatus) return null;
  const text = attachment.rcsSendStatus === "sending" ? peppyCopy.rcs_media_state_sending
    : attachment.rcsSendStatus === "sent" ? peppyCopy.rcs_media_state_sent
      : attachment.rcsSendStatus === "outcome_unknown" ? peppyCopy.rcs_media_state_unknown
        : attachment.rcsSendStatus === "send_failed" ? peppyCopy.rcs_media_state_send_failed
        : peppyCopy.rcs_media_state_not_sent;
  const icon = attachment.rcsSendStatus === "sending" ? <Loader2 className="tile-action-spinner" data-motion="live" size={12} aria-hidden />
    : attachment.rcsSendStatus === "sent" ? <Check size={12} aria-hidden />
      : attachment.rcsSendStatus === "outcome_unknown" || attachment.rcsSendStatus === "send_failed" ? <TriangleAlert size={12} aria-hidden />
        : <X size={12} aria-hidden />;
  return <small data-rcs-media-status data-rcs-media-state={attachment.rcsSendStatus} data-rcs-media-terminal-failure={attachment.rcsSendStatus === "send_failed" || undefined}>{icon}{text}</small>;
}

/** Image-only MMS and RCS messages render as media tiles, not as articles, so they are not keyboard roving stops. */
function isImageRun(message: MessageView): boolean {
  return (message.transport === "mms" || message.transport === "rcs") && message.attachments.length > 0 && message.attachments.every((attachment) => attachment.mediaType.startsWith("image/"));
}

/** Status of an outgoing reaction text, mirrored read-only on its text-sourced own chip. */
function textChipState(status: MessageStatus | undefined): OwnChipState {
  if (status === "queued-local" || status === "server-accepted" || status === "gateway-persisted" || status === "preparing" || status === "submitted") return "sending";
  if (status === "failed-before-submit" || status === "failed-confirmed") return "not_sent";
  if (status === "unknown") return "unknown";
  return "sent";
}

function withTextStatus(badges: readonly MergedReactionBadge[], state: OwnChipState | undefined): MergedReactionBadge[] {
  if (!state || state === "sent") return [...badges];
  return badges.map((badge) => badge.own?.source === "text" ? { ...badge, own: { ...badge.own, state } } : badge);
}

function showsReactionNoticeMeta(message: MessageView): boolean {
  return message.sender === "self" && Boolean(message.status && ["failed-before-submit", "failed-confirmed", "unknown"].includes(message.status));
}

export type ReactionLayoutSnapshot = { bottom: boolean; anchor: { row: HTMLElement; top: number } | null };
type ReactionHintLayoutProps = {
  suppressed: ReadonlySet<string>;
  capture(): ReactionLayoutSnapshot | null;
  restore(snapshot: ReactionLayoutSnapshot): void;
  children: ReactNode;
};

class ReactionHintLayout extends Component<ReactionHintLayoutProps, Record<string, never>, ReactionLayoutSnapshot | null> {
  getSnapshotBeforeUpdate(previous: ReactionHintLayoutProps): ReactionLayoutSnapshot | null {
    const changed = previous.suppressed.size !== this.props.suppressed.size
      || [...this.props.suppressed].some(id => !previous.suppressed.has(id));
    return changed ? this.props.capture() : null;
  }

  componentDidUpdate(_previous: ReactionHintLayoutProps, _state: Record<string, never>, snapshot: ReactionLayoutSnapshot | null) {
    if (snapshot) this.props.restore(snapshot);
  }

  render() {
    return this.props.children;
  }
}

function PendingSendRow({ pending, message, attachmentViews, onOpenExternal }: {
  pending: PendingSend;
  message: MessageView;
  attachmentViews: Record<string, AttachmentView>;
  onOpenExternal?: (url: string) => Promise<void>;
}) {
  return (
    <div
      className="message-row self"
      data-pending-send-id={pending.id}
      data-sender="self"
      aria-hidden="true"
    >
      <article className="message-bubble self" data-pending-send-id={pending.id}>
        {message.body && <p><MessageText text={message.body} onOpenExternal={onOpenExternal} /></p>}
        {pending.content.attachmentIds.map((id) => {
          const attachment = attachmentViews[id];
          return (
            <div key={id} className="file-card" data-pending-attachment-id={id}>
              {attachment?.mediaType.startsWith("image/") ? <Image size={16} aria-hidden /> : <FileText size={16} aria-hidden />}
              <span><bdi>{attachment?.name ?? "Attachment"}</bdi></span>
              {attachment && <small>{fileSize(attachment.byteSize)}</small>}
            </div>
          );
        })}
      </article>
      <MessageMeta message={message} />
    </div>
  );
}

export const MessageList = memo(function MessageList({
  conversation,
  loading,
  revalidating = false,
  historyHidden = false,
  historyRevealed = false,
  suppressEmptyPrompt = false,
  registerRow,
  publicCopies,
  onPublish,
  onRetryAttachment,
  onSaveAttachment,
  listRef,
  onScroll,
  onWheel,
  hasOlderMessages,
  historyLoading,
  historyError,
  historyErrorDirection,
  onLoadOlder,
  suppressHistoryAnnouncements,
  historyExhausted,
  onStartConversation,
  onOpenMedia,
  requestOriginal,
  checkOriginal,
  releaseMedia,
  mediaRetryKey,
  onOpenExternal,
  onCopyOneTimeCode,
  searchTargetId,
  detachedHistory,
  onLoadNewer,
  onGoToLatest,
  compactTimestamps,
  showSenderAvatars,
  onOpenSender,
  senderLocked,
  resolution,
  showReactions,
  writesPaused,
  actorName,
  onOpenReactionTarget,
  onOpenReply,
  onReply,
  canReply,
  pluginActions,
  announcement,
  announceReaction,
  pendingReactionId,
  reactionFeedback,
  seenReactions,
  seenReactionsRevision = 0,
  pendingSeenReactionIds,
  badgeObservation,
  captureReactionLayout,
  restoreReactionLayout,
  toneOverrides = {},
  onEditGroupResend,
  onEditRcsUnsent,
  onCreateGroupAgain,
  takeSendCancellationSequence,
  onSendCancellationRequested,
  pendingSends,
  pendingReactionStore,
  attachmentViews,
  typingRow,
  reactionRouteOffline = false,
}: {
  conversation?: ConversationView;
  /** The gateway that carries this conversation's reactions is not online. */
  reactionRouteOffline?: boolean;
  /** Copies a refused group message's body back into the composer. Nothing is sent. */
  onEditGroupResend?(message: MessageView): void;
  /** Copies an RCS message's unsent attachments (and its text, when the text carrier was unsent) back into the composer. Nothing is sent. */
  onEditRcsUnsent?(message: MessageView): void;
  /** Copies an unconfirmed group create's body back into the composer behind its confirmation. Nothing is sent. */
  onCreateGroupAgain?(message: MessageView): void;
  takeSendCancellationSequence?(): number;
  onSendCancellationRequested?(message: MessageView, sequence: number): void;
  loading: boolean;
  revalidating?: boolean;
  /** Hides the list while a compose's recipients move drafts and the earlier history is still unsettled. */
  historyHidden?: boolean;
  suppressEmptyPrompt?: boolean;
  /** Marks the list for the one-time reveal fade after `historyHidden` clears. */
  historyRevealed?: boolean;
  registerRow: RowRegistry;
  publicCopies: Record<string, PublicCopy>;
  onPublish(attachment: AttachmentView): void;
  onRetryAttachment(attachment: AttachmentView): void;
  onSaveAttachment(attachment: AttachmentView): void;
  listRef: RefCallback<HTMLDivElement>;
  onScroll(): void;
  onWheel(event: WheelEvent<HTMLDivElement>): void;
  hasOlderMessages: boolean;
  historyLoading: boolean;
  historyError: string | null;
  onLoadOlder(control: HTMLElement): void;
  historyErrorDirection: "older" | "newer";
  suppressHistoryAnnouncements: boolean;
  historyExhausted: boolean;
  onStartConversation?: () => void;
  onOpenMedia(item: { attachment: AttachmentView; message: MessageView }): void;
  requestOriginal(id: string): Promise<{ state: "ready"; url: string } | { state: "pending" }>;
  checkOriginal(id: string): Promise<{ state: "ready"; url: string } | { state: "pending" }>;
  releaseMedia(id: string, url: string): void;
  mediaRetryKey: unknown;
  onOpenExternal?: (url: string) => Promise<void>;
  onCopyOneTimeCode(target: OneTimeCodeTarget, code: string): Promise<void>;
  searchTargetId?: string;
  detachedHistory?: DetachedHistory;
  onLoadNewer(control: HTMLElement): void;
  onGoToLatest(): void;
  compactTimestamps: boolean;
  showSenderAvatars: boolean;
  onOpenSender?: (address: string) => void;
  senderLocked: boolean;
  resolution: ContactResolutionMap;
  showReactions: boolean;
  writesPaused: boolean;
  actorName: ActorName;
  onOpenReactionTarget(reaction: MessageView, notice: ReactionNoticeInfo): void;
  /** Locates a reply's original message in this conversation, or highlights it when it is already loaded. */
  onOpenReply(messageId: string): void;
  /** Reply from the reaction bar: sets the conversation's reply target. */
  onReply(message: MessageView): void;
  /** False when the conversation cannot take a reply (a group the user left, or a read-only composer). Hides Reply. */
  canReply: boolean;
  pluginActions?: MessagePluginActions;
  /** The latest reaction announcement; `ReactionAnnouncer` renders it outside the log. Owned by App, so the composer can announce too. */
  announcement: Announcement;
  announceReaction(text: string, alert?: boolean): void;
  pendingReactionId?: string;
  reactionFeedback?: { reactionId: string; message: string };
  seenReactions: SeenReactionLedger;
  seenReactionsRevision?: number;
  pendingSeenReactionIds: ReadonlySet<string>;
  badgeObservation: { root: HTMLElement | null; obscuredBottom: number | null; enabled: boolean; canRecord(): boolean; onSeen(ids: readonly string[]): void };
  captureReactionLayout(): ReactionLayoutSnapshot | null;
  restoreReactionLayout(snapshot: ReactionLayoutSnapshot): void;
  toneOverrides?: Record<string, number>;
  pendingSends: PendingSend[];
  pendingReactionStore: PendingReactionStore;
  attachmentViews: Record<string, AttachmentView>;
  typingRow?: TypingRowData;
}) {
  const sendAgainStore = useContext(SendAgainStoreContext);
  const reactions = useMemo(() => showReactions && conversation ? linkReactions(conversation.messages) : NO_REACTIONS, [showReactions, conversation?.messages]);
  const [focusedNoticeId, setFocusedNoticeId] = useState<string>();
  const reactionsEnabled = Boolean(bridge.react_to_message) && Boolean(conversation);
  // A callback ref in state, so the listeners re-attach whenever the content node is replaced.
  const [reactionContent, setReactionContent] = useState<HTMLDivElement | null>(null);
  const reactionBarRef = useRef<HTMLDivElement>(null);
  const reaction = useReactionTarget(reactionContent, reactionBarRef, reactionsEnabled);
  const reactionEligible = (message: MessageView) => reactionsEnabled && isReactionEligible(message, conversation?.reactionSupport);
  // Each message's hint follows its own bar: "react or reply" only where that bar offers Reply.
  const replyable = (message: MessageView) => canReply && replyAvailable(message, conversation?.reactionSupport, reactionRouteOffline, pendingReactionStore.isInFlight(message.id));
  const pendingRequests = usePendingReactions(pendingReactionStore);
  const overlayFor = (message: MessageView) => {
    const pending = pendingRequests.get(message.id);
    return pending && pending.conversationId === conversation?.id && (!message.ownReactionRequest || pending.installedAt === undefined) ? pending : undefined;
  };
  const effectiveMessages = useMemo(() => (conversation?.messages ?? []).map((message) => {
    const pending = overlayFor(message);
    return pending?.route === "native"
      ? { ...message, ownReactionRequest: pending.request } : message;
  }), [conversation?.id, conversation?.messages, pendingRequests]);
  const messagesById = useMemo(() => new Map(effectiveMessages.map((message) => [message.id, message])), [effectiveMessages]);
  useEffect(() => {
    if (!conversation) return;
    for (const pending of pendingReactionStore.observe(conversation.id, conversation.messages)) {
      if (pending.route === "text") continue;
      const message = conversation.messages.find((candidate) => candidate.id === pending.messageId);
      if (!message || message.ownReactionRequest) continue;
      const copy = requestAnnouncement(pending.request, undefined, nativeSelection(message));
      if (copy.alert) announceReaction(copy.alert, true);
      else if (copy.polite) announceReaction(copy.polite);
    }
  }, [conversation?.id, conversation?.messages, pendingReactionStore]);
  // Keyboard stops are articles only: media runs have their own tile focus, so they are not roving stops.
  const roving = useRovingMessages(useMemo(() => (conversation?.messages ?? [])
    .filter((message) => reactionEligible(message) && !isImageRun(message))
    .map((message) => message.id), [conversation?.messages, reactionsEnabled, conversation?.reactionSupport]), reaction.reveal);
  const textOwnStatus = useMemo(() => {
    const states = new Map<string, OwnChipState>();
    for (const message of conversation?.messages ?? []) {
      const notice = reactions.notices.get(message.id);
      if (!notice?.targetId || message.sender !== "self" || notice.action !== "add") continue;
      states.set(notice.targetId, textChipState(message.status));
    }
    return states;
  }, [conversation?.messages, reactions]);
  const computeBadges = (message: MessageView): MergedReactionBadge[] | undefined => {
    const current = messagesById.get(message.id) ?? message;
    const pending = overlayFor(message);
    const textOverlay = pending?.route === "text" ? pending : undefined;
    const merged = mergeReactions({ parsed: reactions.badges.get(message.id), native: current.reactions, ownRequest: textOverlay?.request ?? current.ownReactionRequest, ownRequestSource: textOverlay ? "text" : "native" });
    return merged.length ? withTextStatus(merged, textOverlay ? undefined : textOwnStatus.get(message.id)) : undefined;
  };
  /** Chips for a message, in its row or overlaid on a photo of a media run. */
  const badgeElement = (message: MessageView, placement: "row" | "overlay-bottom-start") => {
    const badges = badgesFor(message);
    return badges && <ReactionBadges
      messageId={message.id}
      badges={badges}
      actorName={actorName}
      chipRef={chipRef}
      placement={placement}
      onOwnChip={(badge) => {
        if (badge.own?.source !== "native" || pendingReactionStore.isInFlight(message.id)) return;
        const anchor = document.activeElement;
        if (anchor instanceof HTMLElement && anchor.matches('[data-reaction-own="true"][data-reaction-state="sent"]') && anchor.closest("[data-reaction-badges]")?.getAttribute("data-reaction-badges") === message.id) {
          const target = anchor.closest<HTMLElement>("[data-message-row]")?.querySelector<HTMLElement>("article[data-message-id], [data-reaction-message]");
          if (target) reaction.restoreFocus(target);
        }
        pickFor(message.id, null);
      }}
      writesPaused={writesPaused}
      onRetry={(_requestId, emoji) => { if (!writesPaused) pickFor(message.id, emoji); }}
      onDismiss={(requestId) => { void dismissRequest(requestId); }}
    />;
  };
  /** Sends a pick from a chip (retry, or removing an own chip), with its polite line. */
  const pickFor = (messageId: string, emoji: string | null) => {
    if (writesPaused || pendingReactionStore.isInFlight(messageId)) return;
    const message = messagesById.get(messageId);
    const selected = message ? nativeSelection(message) : undefined;
    announceReaction(pickAnnouncement({ route: "native", emoji: emoji ?? selected ?? "", selected, removing: emoji === null }));
    void submitReaction(messageId, emoji);
  };
  const submitReaction = async (messageId: string, emoji: string | null): Promise<ReactionSubmitView | undefined> => {
    const reactToMessage = bridge.react_to_message;
    if (writesPaused || !conversation || !reactToMessage) return undefined;
    const message = messagesById.get(messageId);
    const previousEmoji = message ? nativeSelection(message) ?? undefined : undefined;
    const submission = pendingReactionStore.submit({ conversationId: conversation.id, messageId, route: message?.reactable ?? "native", emoji, previousEmoji }, () => reactToMessage({ messageId, emoji }));
    if (!submission) return undefined;
    let result: ReactionSubmitView | undefined;
    try {
      result = await submission;
    } catch {
      announceReaction(UNREACHABLE_COPY, true);
      return undefined;
    }
    if (result && !result.accepted && result.reason) announceReaction(REFUSAL_COPY[result.reason], true);
    return result;
  };
  const dismissRequest = async (requestId: string) => {
    try {
      await bridge.dismiss_reaction_request?.({ requestId });
    } catch {
      announceReaction(UNREACHABLE_COPY, true);
    }
  };
  // Announces request transitions (failed, unknown, and resolved to sent) as they happen, not on first render.
  const requestStates = useRef(new Map<string, RequestSnapshot>());
  useEffect(() => {
    const seen = requestStates.current;
    for (const message of conversation?.messages ?? []) {
      const request = message.ownReactionRequest;
      const next: RequestSnapshot | undefined = request && { requestId: request.requestId, state: request.state, emoji: request.emoji, previousEmoji: request.previousEmoji };
      const previous = seen.get(message.id);
      // Only a request seen before can change; a request first seen on load is not news.
      if (previous) {
        const copy = requestAnnouncement(previous, next, nativeSelection(message));
        if (copy.alert) announceReaction(copy.alert, true);
        else if (copy.polite) announceReaction(copy.polite);
      }
      if (next) seen.set(message.id, next);
      else seen.delete(message.id);
    }
  }, [announceReaction, conversation?.messages]);
  const [cancellingMessageIds, setCancellingMessageIds] = useState<ReadonlySet<string>>(new Set());
  const [localCancellationStates, setLocalCancellationStates] = useState<ReadonlyMap<string, LocalCancellationState>>(new Map());
  const cancellingMessageIdsRef = useRef(new Set<string>());
  const cancellationRequestIds = useRef(new Map<string, number>());
  const cancellationFocusIntents = useRef(new Map<string, FocusIntent>());
  const cancellationViewGeneration = useRef(0);
  const cancellationStates = useRef(new Map<string, CancellationState | undefined>());
  useEffect(() => {
    cancellationViewGeneration.current += 1;
    return () => {
      cancellationViewGeneration.current += 1;
      cancellationRequestIds.current.clear();
      cancellingMessageIdsRef.current.clear();
      cancellationFocusIntents.current.forEach((intent) => intent.dispose());
      cancellationFocusIntents.current.clear();
    };
  }, [conversation?.id]);
  cancellationStates.current = new Map(conversation?.messages.map((message) => [message.id, message.sendCancellation?.state]) ?? []);
  // A message in a send-recovery state is terminal: cancel cannot reach the removed phone, so no cancel control or notice.
  const cancellationState = (message: MessageView) => {
    if (message.sendRecovery) return undefined;
    return cancellationDisplayState(message.sendCancellation?.state, localCancellationStates.get(message.id));
  };
  const hasCancellationAction = (message: MessageView) => {
    const state = cancellationState(message);
    return state === "requested" || state === "too-late" || state === "unknown" || state === "failed" || Boolean(message.sender === "self" && message.sendCancellation?.canCancel && !message.sendRecovery && bridge.cancel_send);
  };
  const requestSendCancellation = async (message: MessageView) => {
    if (!bridge.cancel_send || cancellingMessageIdsRef.current.has(message.id)) return;
    const sequence = takeSendCancellationSequence?.() ?? 0;
    const focusIntent = watchFocusIntent(document.activeElement instanceof HTMLElement ? document.activeElement : null);
    const requestId = (cancellationRequestIds.current.get(message.id) ?? 0) + 1;
    const viewGeneration = cancellationViewGeneration.current;
    cancellationRequestIds.current.set(message.id, requestId);
    if (focusIntent) cancellationFocusIntents.current.set(message.id, focusIntent);
    cancellingMessageIdsRef.current.add(message.id);
    setCancellingMessageIds(new Set(cancellingMessageIdsRef.current));
    let replacementFocusPending = false;
    try {
      const cancellation = await bridge.cancel_send({ messageId: message.id });
      const currentState = cancellationStates.current.get(message.id);
      if (cancellationViewGeneration.current !== viewGeneration || cancellationRequestIds.current.get(message.id) !== requestId || currentState === "confirmed" || currentState === "too-late" || currentState === "unknown") return;
      if (cancellation.state === "requested") {
        setLocalCancellationStates(states => new Map(states).set(message.id, "requested"));
        onSendCancellationRequested?.(message, sequence);
        replacementFocusPending = true;
        requestAnimationFrame(() => {
          const ownsIntent = cancellationFocusIntents.current.get(message.id) === focusIntent;
          const activeElement = document.activeElement;
          const canRestoreFocus = focusIntent && !focusIntent.userMovedFocus && (activeElement === focusIntent.origin || activeElement === document.body);
          if (ownsIntent) cancellationFocusIntents.current.delete(message.id);
          focusIntent?.dispose();
          if (cancellationViewGeneration.current === viewGeneration && cancellationRequestIds.current.get(message.id) === requestId && canRestoreFocus)
            document.querySelector<HTMLElement>(`[data-message-cancellation="${message.id}"]`)?.focus();
        });
      } else if (cancellation.state === "too-late" || cancellation.state === "unknown") {
        const terminalState = cancellation.state;
        setLocalCancellationStates(states => new Map(states).set(message.id, terminalState));
      }
    } catch {
      if (cancellationViewGeneration.current === viewGeneration && cancellationRequestIds.current.get(message.id) === requestId)
        setLocalCancellationStates(states => new Map(states).set(message.id, "failed"));
    } finally {
      if (cancellationViewGeneration.current !== viewGeneration || cancellationRequestIds.current.get(message.id) !== requestId) return;
      if (!replacementFocusPending) {
        if (cancellationFocusIntents.current.get(message.id) === focusIntent) cancellationFocusIntents.current.delete(message.id);
        focusIntent?.dispose();
      }
      cancellingMessageIdsRef.current.delete(message.id);
      setCancellingMessageIds(new Set(cancellingMessageIdsRef.current));
    }
  };
  useEffect(() => {
    setLocalCancellationStates((states) => {
      const next = new Map(states);
      conversation?.messages.forEach((message) => {
        const authoritative = message.sendCancellation?.state;
        if (authoritative === "confirmed" || authoritative === "too-late" || authoritative === "unknown" || (authoritative === "requested" && next.get(message.id) === "requested")) next.delete(message.id);
      });
      return next;
    });
  }, [conversation?.messages]);
  const committedTail = useRef<string | undefined>(undefined);
  const liveMessages = !loading && !historyHidden && !detachedHistory && conversation ? conversation.messages : undefined;
  const priorTailIndex = committedTail.current && liveMessages
    ? liveMessages.findIndex((message) => message.id === committedTail.current) : -1;
  const prepaintOwnTextBadges = priorTailIndex < 0 ? [] : (liveMessages ?? []).slice(priorTailIndex + 1).flatMap((message) => {
    const notice = reactions.notices.get(message.id);
    if (message.sender !== "self" || notice?.action !== "add" || !notice.targetId) return [];
    const badge = reactions.badges.get(notice.targetId)?.find((candidate) => candidate.emoji === notice.emoji && candidate.reactionIds.includes(message.id));
    return badge ? [{ key: ownTextChipKey(notice.targetId, notice.emoji), reactionIds: [message.id] }] : [];
  });
  useLayoutEffect(() => {
    committedTail.current = liveMessages?.at(-1)?.id;
  });
  const { register: chipRef, visibleOwnTextReactionIds } = useSeenBadges({
    ...badgeObservation,
    badges: [...reactions.badges].flatMap(([id, badges]) => badges.map(badge => ({ key: JSON.stringify([id, badge.emoji]), reactionIds: badge.reactionIds }))),
    prepaintOwnTextBadges,
  });
  const suppressed = useMemo(() => new Set((conversation?.messages ?? []).filter(message => reactions.notices.has(message.id)
    && (seenReactions.has(conversation!.id, message.id) || pendingSeenReactionIds.has(message.id) || visibleOwnTextReactionIds.has(message.id)) && !showsReactionNoticeMeta(message)
    && pendingReactionId !== message.id && reactionFeedback?.reactionId !== message.id
    && searchTargetId !== message.id && focusedNoticeId !== message.id).map(message => message.id)),
  [conversation, focusedNoticeId, pendingReactionId, pendingSeenReactionIds, reactionFeedback?.reactionId, reactions.notices, searchTargetId, seenReactions, seenReactionsRevision, visibleOwnTextReactionIds]);
  const pendingById = useMemo(() => new Map(pendingSends.map((pending) => [pending.id, pending])), [pendingSends]);
  const visualMessages = useMemo<MessageView[]>(() => !conversation ? [] : [
    ...conversation.messages.filter(message => message.sendCancellation?.state !== "confirmed" && !suppressed.has(message.id)),
    ...pendingSends.map((pending): MessageView => ({
      id: pending.id,
      revision: "pending",
      sender: "self",
      body: pending.content.text,
      timestamp: new Date(pending.createdAt).toISOString(),
      status: "queued-local",
      attachments: [],
    })),
  ], [conversation, pendingSends, suppressed]);
  // Each message's badges are projected once per change to its inputs; rows read the map instead of re-merging on every render.
  const badgesByMessageId = useMemo(() => new Map((conversation?.messages ?? []).map((message) => [message.id, computeBadges(message)] as const)), [conversation?.id, conversation?.messages, messagesById, pendingRequests, reactions, textOwnStatus]);
  // Pending rows and hidden messages are not in the map, so they keep the direct computation.
  const badgesFor = (message: MessageView): MergedReactionBadge[] | undefined => badgesByMessageId.has(message.id) ? badgesByMessageId.get(message.id) : computeBadges(message);
  const chains = useMemo(() => resendChains(visualMessages, {
    transientLink: (id) => sendAgainStore?.sentAgainFor(id),
    keepVisible: (message) => Boolean(badgesFor(message)?.length || message.ownReactionRequest ||
      reactions.notices.has(message.id) || hasCancellationAction(message) || cancellationState(message) ||
      (message.sendCancellation && message.sendCancellation.state !== "none") ||
      message.id === searchTargetId || pendingById.has(message.id)),
  }), [localCancellationStates, messagesById, pendingById, pendingRequests, reactions, searchTargetId, sendAgainStore, textOwnStatus, visualMessages]);
  const shownMessages = useMemo(() => visualMessages.filter((message) => !chains.hidden.has(message.id)), [chains, visualMessages]);
  const isGroup = Boolean(conversation?.group) || (conversation?.participants?.length ?? 0) > 1;
  const timeline = useMemo(
    () => !conversation ? [] : interleaveGroupNotices(groupMessages(shownMessages), groupNoticeItems(conversation.group?.notices)),
    [conversation, shownMessages],
  );
  const metaFacts = useMemo(
    () => compactTimestamps
      ? new Map(shownMessages.map((message) => [message.id, messageMetaFacts(message, chains.byLatest.get(message.id), sendAgainStore?.sentAgainFor(message.id))]))
      : undefined,
    [chains, compactTimestamps, sendAgainStore, shownMessages],
  );
  const factsOf = (message: MessageView) => metaFacts!.get(message.id)!;
  const burst = useMemo(
    () => compactTimestamps && metaFacts
      ? consolidateBurstMeta(timeline.flatMap((item): BurstTimelineEntry<MessageView>[] => item.kind === "notice"
        ? [{ kind: "boundary" }]
        : item.group.messages.map((message) => reactions.notices.has(message.id) ? { kind: "boundary" } : { kind: "message", message })), {
        id: (message) => message.id,
        senderKey: (message) => message.sender === "self" ? "self" : !isGroup ? "other" : message.senderAddress ? `other:${message.senderAddress}` : undefined,
        timestamp: (message) => message.timestamp,
        statusAt: (message) => message.statusAt,
        // desktop-api sets timeFallback only when timestamp is empty and clears statusAt on Read, so fallback never shadows a real time.
        fallbackTime: (message) => message.timeFallback?.at,
        orderedAt: (message) => message.orderedAt,
        timeShown: (message) => metaFacts.get(message.id)!.validTime,
        statusKey: (message) => metaFacts.get(message.id)!.consolidatableStatus,
      })
      : EMPTY_BURST,
    [compactTimestamps, isGroup, metaFacts, reactions.notices, timeline],
  );
  const senderEdges = useMemo(
    () => isGroup && timeline.length
      ? senderRunEdges(timeline, {
        key: (item) => item.id,
        identity: (item) => {
          if (item.kind === "notice") return { kind: "boundary" };
          const message = item.group.messages[0];
          if (message.sender === "self") return { kind: "outgoing" };
          if (reactions.notices.has(message.id)) return { kind: "boundary" };
          return { kind: "incoming", address: message.senderAddress };
        },
        endsRunAfter: (item) => {
          if (!compactTimestamps || item.kind === "notice") return false;
          const message = item.group.messages.at(-1)!;
          return burst.burstEndIds.has(message.id);
        },
      })
      : EMPTY_SENDER_EDGES,
    [burst, compactTimestamps, isGroup, reactions.notices, timeline],
  );
  if (loading || historyHidden)
    return (
      <div
        ref={listRef}
        id="message-list"
        role="log"
        aria-label="Messages"
        aria-busy="true"
        tabIndex={-1}
        onScroll={onScroll}
        onWheel={onWheel}
      >
        {historyHidden ? null : <p>Loading conversation…</p>}
      </div>
    );
  if (!conversation)
    return (
      <div
        ref={listRef}
        id="message-list"
        role="log"
        aria-label="Messages"
        tabIndex={-1}
        onScroll={onScroll}
        onWheel={onWheel}
      >
        <div id="no-selection-state">
          <div id="no-selection-primary">
            <MessageSquare size={32} aria-hidden />
            {onStartConversation ? (
              <>
              <p>No conversation selected</p>
              <button
                id="new-conversation-cta"
                className="primary-button"
                type="button"
                data-action="new-conversation"
                onClick={onStartConversation}
              >
                <MessageSquarePlus size={16} aria-hidden />
                New conversation
              </button>
              </>
            ) : (
              <p>Select a conversation or start a new message</p>
            )}
          </div>
        </div>
      </div>
    );
  const conversationToneSeed = conversationAvatar({ id: conversation.id, name: conversation.name, participants: conversation.participants, recipientless: conversation.recipientlessDraft }).seed;
  const incomingMessageTone = (message: MessageView) => message.sender === "other" ? toneStyle(incomingToneSeed(conversationToneSeed, message.senderAddress), toneOverrides) : undefined;
  const registerMessageRow = (message: MessageView, row: HTMLElement | null) => {
    registerRow(message.id, row);
    const chain = chains.byLatest.get(message.id);
    registerResendRows(chain, row, registerRow);
  };
  const hiddenMetaTitle = (message: MessageView) => {
    const timeHidden = burst.hiddenTimeIds.has(message.id);
    const statusHidden = burst.hiddenStatusIds.has(message.id);
    if (!timeHidden && !statusHidden) return undefined;
    const facts = factsOf(message);
    return [timeHidden ? facts.formattedTime : undefined, statusHidden ? facts.consolidatableLabel(timeHidden) : undefined].filter(Boolean).join(", ") || undefined;
  };
  const senderRun = (group: ReturnType<typeof groupMessages>[number]) => {
    const message = group.messages[0];
    const edge = senderEdges.get(group.id);
    if (!edge) return undefined;
    const label = senderLabel(message.senderAddress, resolution, message.senderName);
    const actionable = Boolean(message.senderAddress && onOpenSender && !senderLocked);
    const openSender = () => message.senderAddress && onOpenSender?.(message.senderAddress);
    const labelNode = edge.start ? actionable ? (
      <button type="button" className="message-sender-label" data-sender-label={message.senderAddress} data-sender-known={label.isName} aria-label={label.contact ? `Open ${label.text} in Contacts` : `Add ${label.text} to contacts`} onClick={openSender}>{label.text}</button>
    ) : <span className="message-sender-label" data-plain data-sender-unknown={message.senderAddress ? undefined : true} data-sender-label={message.senderAddress} data-sender-known={label.isName} aria-hidden="true" title={label.text}>{label.text}</span> : undefined;
    const avatar = edge.end && showSenderAvatars ? <span className="message-sender-avatar" data-sender-avatar={message.senderAddress} data-clickable={actionable || undefined} aria-hidden="true" onClick={actionable ? openSender : undefined}><ContactAvatar size={24} seed={incomingToneSeed(conversationToneSeed, message.senderAddress)} name={label.isName ? label.text : undefined} photoDataUrl={resolution[message.senderAddress ?? ""]?.photoDataUrl} toneOverrides={toneOverrides} /></span> : undefined;
    return { edge, label, labelNode, avatar };
  };
  return (
    <ReactionHintLayout suppressed={suppressed} capture={captureReactionLayout} restore={restoreReactionLayout}>
    <div
      ref={listRef}
      id="message-list"
      role="log"
      aria-label="Messages"
      data-revalidating={revalidating ? "true" : undefined}
      data-history-revealed={historyRevealed ? "" : undefined}
      tabIndex={-1}
      onScroll={onScroll}
      onWheel={onWheel}
      onFocusCapture={(event) => setFocusedNoticeId((event.target as HTMLElement).closest<HTMLElement>("[data-reaction-notice]")?.dataset.reactionNotice)}
      onBlurCapture={(event) => {
        setFocusedNoticeId((event.relatedTarget as HTMLElement | null)?.closest<HTMLElement>("[data-reaction-notice]")?.dataset.reactionNotice);
      }}
    >
      {searchTargetId && <span id="search-result-message-hint" className="sr-only">Search result message</span>}
      {detachedHistory && <section id="detached-history-status" aria-label="Search history position">
        <span role="status">Viewing messages near a search result.</span>
        {detachedHistory.hasNewer && <button id="history-load-newer-button" className="secondary-button" type="button" disabled={Boolean(detachedHistory.pendingLoad)} onClick={(event) => onLoadNewer(event.currentTarget)}>Load newer messages</button>}
        <button id="history-go-latest-button" className="secondary-button" type="button" disabled={Boolean(detachedHistory.pendingLoad)} onClick={onGoToLatest}>Go to latest</button>
      </section>}
      {(historyLoading || historyError || hasOlderMessages || detachedHistory?.pendingLoad === "newer") && <div id="history-load-band" className="history-load-band" tabIndex={-1} data-history-state={historyLoading || detachedHistory?.pendingLoad === "newer" ? "loading" : historyError ? "error" : "idle"}>
        {historyLoading && !historyError && <span id="history-load-indicator" className="history-load-indicator" data-motion="live" role="status">Loading older messages…</span>}
        {detachedHistory?.pendingLoad === "newer" && <span id="history-load-newer-indicator" className="history-load-indicator" data-motion="live" role="status">Loading newer messages…</span>}
        {historyError && <div id="history-load-error" className="history-load-error" role="alert">Couldn&apos;t load {historyErrorDirection} messages. <button id="history-retry-button" className="history-divider-action" type="button" aria-label={`Retry loading ${historyErrorDirection} messages`} disabled={historyLoading || Boolean(detachedHistory?.pendingLoad)} onClick={historyErrorDirection === "newer" ? (event) => onLoadNewer(event.currentTarget) : (event) => onLoadOlder(event.currentTarget)}>Retry</button></div>}
        {!historyLoading && !historyError && hasOlderMessages && <button id="history-load-button" className="history-divider-action" type="button" onClick={(event) => onLoadOlder(event.currentTarget)}>Load older messages</button>}
      </div>}
      <div ref={setReactionContent} id="message-list-content" aria-live={suppressHistoryAnnouncements ? "off" : undefined} onKeyDown={roving.onKeyDown}>
        {conversation.messages.filter(message => suppressed.has(message.id)).map(message => <ReactionNotice key={message.id} reaction={message} notice={reactions.notices.get(message.id)!} actorName={actorName} rowRef={row => registerRow(message.id, row)} onOpen={onOpenReactionTarget} suppressedHint />)}
        {conversation.source && !hasOlderMessages && conversation.messages.length > 0 && <div id="network-timeline-notice" className="timeline-notice" data-network={conversation.source.network}>
          <span className="timeline-notice-text">{`Messages from ${conversation.source.label}, synced by your Peppy connector`}</span>
        </div>}
        {historyExhausted && <p id="history-beginning-marker" className="history-load-band" data-history-state="beginning">Beginning of conversation</p>}
        {!visualMessages.length && !suppressEmptyPrompt && <p>Start the conversation.</p>}
        {timeline.map((item) => {
          if (item.kind === "notice") return <GroupNotice key={item.id} notice={item.notice} displayName={(address) => displayAddressName(address, resolution)} />;
          const group = item.group;
          const message = group.messages[0];
          const pending = pendingById.get(message.id);
          if (pending) return <PendingSendRow key={pending.id} pending={pending} message={message} attachmentViews={attachmentViews} onOpenExternal={onOpenExternal} />;
          const reactionNotice = reactions.notices.get(message.id);
          const imageRun = group.messages.every((candidate) => (candidate.transport === "mms" || candidate.transport === "rcs") && candidate.attachments.length > 0 && candidate.attachments.every((attachment) => attachment.mediaType.startsWith("image/")));
          const sender = senderRun(group);
          const resendFor = (candidate: MessageView) => {
            const needsMemberReview = candidate.groupHint === "members_changed" || candidate.attachments.some((attachment) => attachment.rcsSendStatus === "members_changed");
            if (needsMemberReview && onEditGroupResend) return () => onEditGroupResend(candidate);
            if (onEditRcsUnsent && candidate.attachments.some((attachment) => attachment.rcsSendStatus === "not_sent")) return () => onEditRcsUnsent(candidate);
            return undefined;
          };
          const renderMessageNotice = (candidate: MessageView) => {
            const outcome = cancellationState(candidate);
            if (outcome !== "too-late" && outcome !== "failed" && outcome !== "unknown") return undefined;
            const id = `message-cancellation-notice-${candidate.id}`;
            return { id, content: <SendCancellationNotice id={id} messageId={candidate.id} outcome={outcome} /> };
          };
          if (imageRun) return <MediaGrid key={group.id} messages={group.messages} onOpen={onOpenMedia} reactable={reactionEligible} replyable={replyable} renderBadges={(candidate) => badgeElement(candidate, "overlay-bottom-start")} renderMessageMeta={(candidate) => <MessageMeta message={candidate} resend={chains.byLatest.get(candidate.id)} hideTime={burst.hiddenTimeIds.has(candidate.id)} hideStatus={burst.hiddenStatusIds.has(candidate.id)} onEditResend={resendFor(candidate)} />} renderCaption={(candidate) => <MessageText text={candidate.body} onOpenExternal={onOpenExternal} />} renderReplyContext={(candidate) => candidate.replyTo ? <ReplyContext reply={candidate.replyTo} sourceMessageId={candidate.id} resolution={resolution} excerpt={replyLineExcerpt(candidate.replyTo, messagesById)} onOpen={onOpenReply} /> : undefined} captionStyle={incomingMessageTone} hasMessageAction={hasCancellationAction} renderMessageAction={(candidate) => cancellationState(candidate) === "requested" ? <SendCancellationPending messageId={candidate.id} waitingForPhone /> : candidate.sender === "self" && candidate.sendCancellation?.canCancel && !candidate.sendRecovery && bridge.cancel_send ? <CancelSendControl messageId={candidate.id} disabled={cancellingMessageIds.has(candidate.id)} onCancel={() => void requestSendCancellation(candidate)} /> : undefined} renderMessageNotice={renderMessageNotice} isMessagePending={(candidate) => cancellationState(candidate) === "requested"} messageRef={(candidate) => (row) => registerMessageRow(candidate, row)} messageTitle={hiddenMetaTitle} senderRun={(candidate) => sender && candidate.id === group.id ? { label: sender.labelNode, avatar: sender.avatar, gutter: showSenderAvatars, ariaName: sender.label.text, start: sender.edge.start, end: sender.edge.end } : undefined} />;
          if (reactionNotice) return <ReactionNotice key={message.id} reaction={message} notice={reactionNotice} actorName={actorName} rowRef={(row) => registerRow(message.id, row)} onOpen={onOpenReactionTarget} busy={pendingReactionId === message.id} feedback={reactionFeedback?.reactionId === message.id ? reactionFeedback.message : undefined} meta={showsReactionNoticeMeta(message) ? <MessageMeta message={message} /> : undefined} />;
          const badges = badgesFor(message);
          const chromeless = message.attachments.length > 0 && message.attachments.every((attachment) => attachment.mediaType.startsWith("video/")) && !message.attachments.some((attachment) => rcsPlaceholderState(attachment));
          const messageCancellationState = cancellationState(message);
          const cancellationPending = messageCancellationState === "requested";
          const cancellationNotice = renderMessageNotice(message);
          const video = chromeless && message.attachments.length === 1 ? message.attachments[0] : undefined;
          const aspectRatio = videoAspectRatio(video?.mediaMeta);
          const bubbleStyle: CSSProperties | undefined = chromeless
            ? aspectRatio ? { "--video-ar": aspectRatio } as CSSProperties : undefined
            : incomingMessageTone(message);
          // The roving stop announces the reaction hint and the badge group together (ux-design E).
          const describedBy = [
            searchTargetId === message.id ? "search-result-message-hint" : undefined,
            roving.stopId === message.id && reactionEligible(message) ? [replyable(message) ? REACTION_HINT_IDS.enter.reply : REACTION_HINT_IDS.enter.react, badges ? `reactions-${message.id}` : undefined].filter(Boolean).join(" ") : undefined,
            cancellationNotice?.id,
          ].filter(Boolean).join(" ") || undefined;
          const bubble = (
            <article
              ref={(row) => registerMessageRow(message, row)}
              data-message-id={message.id}
              data-resend-attempts={chains.byLatest.get(message.id)?.attempts.map((attempt) => attempt.id).join(" ")}
              data-search-target={searchTargetId === message.id || undefined}
              aria-describedby={describedBy}
              data-reaction-ok={reactionEligible(message) ? "" : undefined}
              onFocus={reactionEligible(message) ? () => roving.onArticleFocus(message.id) : undefined}
              tabIndex={searchTargetId === message.id ? -1 : reactionEligible(message) ? (roving.stopId === message.id ? 0 : -1) : message.ownReactionRequest ? -1 : undefined}
              aria-keyshortcuts={reactionEligible(message) ? "Enter" : undefined}
              className={chromeless ? "message-bubble" : `message-bubble ${message.sender}`}
              data-chromeless={chromeless || undefined}
              data-network-placeholder={message.networkPlaceholder}
              data-peppy-tone={(!chromeless && message.sender === "other") || undefined}
              style={bubbleStyle}
              title={hiddenMetaTitle(message)}
            >
              {sender && <span className="sr-only">From {sender.label.text}: </span>}
              {cancellationPending ? <SendCancellationPending messageId={message.id} waitingForPhone /> : <>
                {message.sender === "self" && message.sendCancellation?.canCancel && !message.sendRecovery && bridge.cancel_send && <CancelSendControl messageId={message.id} disabled={cancellingMessageIds.has(message.id)} onCancel={() => void requestSendCancellation(message)} />}
                {!chromeless && message.networkPlaceholder && <NetworkPlaceholder kind={message.networkPlaceholder} networkLabel={conversation?.source?.label ?? ""} />}
                {!chromeless && message.body && <p><MessageText text={message.body} onOpenExternal={onOpenExternal} /></p>}
                {!chromeless && message.subject && <p className="message-subject">Subject: <bdi>{message.subject}</bdi></p>}
              {message.attachments.map((file) => {
                const showRcsStatus = message.attachments.some((attachment) => attachment.rcsSendStatus && attachment.rcsSendStatus !== "sent");
                const copy = publicCopies[file.id];
                const placeholder = rcsPlaceholderState(file);
                const rcsSlotKey = `${message.id}:${rcsAttachmentIndex(message, file)}`;
                const renderAttachment = () => {
                  if (file.rcsState && file.mediaType.startsWith("image/")) return <MediaTile key={rcsSlotKey} attachment={file} message={message} variant="single" onOpen={() => onOpenMedia({ attachment: file, message })} />;
                  if (placeholder) return <RcsMediaFileRow key={rcsSlotKey} messageId={message.id} attachment={file} attachmentIndex={rcsAttachmentIndex(message, file)} size={file.byteSize > 0 ? fileSize(file.byteSize) : undefined} />;
                  if (originalPending(file)) return <MediaTile key={file.id} attachment={file} message={message} variant="single" onOpen={() => onOpenMedia({ attachment: file, message })} />;
                  const shareable =
                    file.remoteState !== "removed_by_storage_policy" && file.state === "ready" && file.mediaType.startsWith("image/");
                  if (file.mediaType.startsWith("video/") || file.mediaType.startsWith("audio/")) return <div key={file.id} data-attachment-id={file.id} data-rcs-media-state={file.rcsState ?? file.rcsSendStatus} data-rcs-media-direction={rcsDirection(file)}><InlineMedia attachment={file} requestOriginal={requestOriginal} checkOriginal={checkOriginal} releaseMedia={releaseMedia} retryKey={mediaRetryKey} /><RcsAttachmentStatus attachment={file} visible={showRcsStatus} /></div>;
                  const removedRemoteOnly = file.remoteState === "removed_by_storage_policy" && !file.localAvailable;
                  const removedWithLocalCopy = file.remoteState === "removed_by_storage_policy" && file.localAvailable;
                  return (
                    <div
                      key={file.id}
                      data-attachment-id={file.id}
                      data-rcs-media-state={file.rcsState ?? file.rcsSendStatus}
                      data-rcs-media-direction={rcsDirection(file)}
                      className="file-card"
                    >
                      {file.previewUrl && (
                        <img
                          src={file.previewUrl}
                          alt={file.name}
                          onError={(event) => {
                            event.currentTarget.hidden = true;
                          }}
                        />
                      )}
                      {file.mediaType.startsWith("image/") ? (
                        <Image size={16} aria-hidden />
                      ) : (
                        <FileText size={16} aria-hidden />
                      )}
                      <span><bdi>{file.name}</bdi></span>
                      <small>
                        {fileSize(file.byteSize)}{removedRemoteOnly ? "" : ` · ${attachmentState(file)}`}
                      </small>
                      <RcsAttachmentStatus attachment={file} visible={showRcsStatus} />
                      {removedRemoteOnly ? <p data-attachment-storage-removed role="status">{attachmentStorageRemovalText(false, peppyCopy).body}</p> : file.retryable && file.transfer && !rcsDirection(file) && (
                        <button className="secondary-button" onClick={() => onRetryAttachment(file)} aria-label={`Retry ${file.transfer} for ${file.name}`}>
                          Retry {file.transfer}
                        </button>
                      )}
                      {removedWithLocalCopy && <p data-attachment-storage-local-copy role="status">{attachmentStorageRemovalText(true, peppyCopy).body}</p>}
                      {!removedRemoteOnly && (!file.mediaType.startsWith("image/") || file.state === "ready") && (
                        <button className="secondary-button" onClick={() => onSaveAttachment(file)} aria-label={`Save ${file.name}`}>
                          Save {file.name}
                        </button>
                      )}
                      {shareable && !copy && (
                        <button
                          className="secondary-button"
                          onClick={() => onPublish(file)}
                          aria-label={`Create public link for ${file.name}`}
                        >
                          Create public link
                        </button>
                      )}
                      {copy && (
                        <div className="public-copy" data-public-copy-for={file.id}>
                          <label>
                            Public link{" "}
                            <span className="public-link-warning" role="status">
                              <ShieldAlert size={12} aria-hidden /> Anyone with this
                              link can view this copy
                            </span>
                            <input
                              readOnly
                              aria-label={`Public link for ${file.name}`}
                              value={copy.url}
                              onFocus={(event) => event.currentTarget.select()}
                            />
                          </label>
                          <small>{expiryText(copy.expiresInSeconds)}</small>
                        </div>
                      )}
                    </div>
                  );
                };
                return file.rcsState && !file.mediaType.startsWith("image/")
                  ? <RcsAttachmentSlot key={rcsSlotKey} slotId={rcsSlotKey} phase={file.rcsState}>{renderAttachment()}</RcsAttachmentSlot>
                  : renderAttachment();
              })}
                {chromeless && <MediaCaption messageId={message.id} sender={message.sender} body={message.body ? <MessageText text={message.body} onOpenExternal={onOpenExternal} /> : undefined} subject={message.subject} toneStyle={incomingMessageTone(message)} />}
              </>}
              {message.sender === "other" && message.oneTimeCode && conversation?.folder !== "spam" && (
                <OneTimeCodeButton key={`${message.id}:${message.oneTimeCode}`} variant="message" hookId={message.id} target={{ kind: "message", messageId: message.id }} code={message.oneTimeCode} onCopy={onCopyOneTimeCode} />
              )}
            </article>
          );
          const replyTo = message.replyTo;
          return (
            <div
              key={message.id}
              className={`message-row ${message.sender}`}
              data-message-row={message.id}
              data-sender={message.sender}
              data-sender-gutter={sender && showSenderAvatars ? "" : undefined}
              data-sender-run-start={sender?.edge.start ? "" : undefined}
              data-sender-run-end={sender?.edge.end ? "" : undefined}
            >
              {sender?.labelNode}
              {replyTo && <ReplyContext reply={replyTo} sourceMessageId={message.id} resolution={resolution} excerpt={replyLineExcerpt(replyTo, messagesById)} onOpen={onOpenReply} />}
              {sender ? <div className="message-sender-line" data-sender-line>{sender.avatar ?? (showSenderAvatars && <span className="message-sender-gutter" aria-hidden="true" />)}{bubble}</div> : bubble}
              {badgeElement(message, "row")}
              {cancellationNotice?.content}
              <MessageMeta message={message} resend={chains.byLatest.get(message.id)} hideTime={burst.hiddenTimeIds.has(message.id)} hideStatus={burst.hiddenStatusIds.has(message.id)} onEditResend={resendFor(message)} onCreateAgain={onCreateGroupAgain ? () => onCreateGroupAgain(message) : undefined} />
            </div>
          );
        })}
        {typingRow && <TypingRow {...typingRow} showSenderAvatars={showSenderAvatars} conversationToneSeed={conversationToneSeed} toneOverrides={toneOverrides} />}
      </div>
    </div>
    {reactionsEnabled && conversation && <MessageReactionLayer
      reaction={reaction}
      isInFlight={pendingReactionStore.isInFlight}
      barRef={reactionBarRef}
      messages={messagesById}
      reactionSupport={conversation.reactionSupport}
      routeOffline={reactionRouteOffline}
      writesPaused={writesPaused}
      nameOf={(candidate) => actorName({ sender: candidate.sender, senderAddress: candidate.senderAddress, senderName: candidate.senderName })}
      announce={announceReaction}
      openPicker={bridge.open_emoji_picker}
      onSubmit={(candidate, emoji) => submitReaction(candidate.id, emoji)}
      onReply={onReply}
      canReply={canReply}
      pluginActions={pluginActions}
    />}
    {/* Outside the log: the hint and both live regions are never announced as list content. */}
    {reactionsEnabled && <span id={REACTION_HINT_IDS.enter.reply} className="sr-only">Press Enter to react or reply.</span>}
    {reactionsEnabled && <span id={REACTION_HINT_IDS.enter.react} className="sr-only">Press Enter to react.</span>}
    {reactionsEnabled && <span id={REACTION_HINT_IDS.r.reply} className="sr-only">Press R to react or reply.</span>}
    {reactionsEnabled && <span id={REACTION_HINT_IDS.r.react} className="sr-only">Press R to react.</span>}
    <ReactionAnnouncer announcement={announcement} />
    </ReactionHintLayout>
  );
});
