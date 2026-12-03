import { Fragment, useEffect, useLayoutEffect, useMemo, useRef, useState, type ReactNode, type RefCallback, type CSSProperties } from "react";
import { ChevronLeft, ChevronRight, WifiOff } from "@peppy/desktop-ui";
import { groupMessages, type GalleryAttachment, type GalleryMessage, type MessageGroup } from "./grouping";
import { MediaSyncButton, MediaTile, useReturnedToHoldGeneration, type SyncState } from "./MediaTile";
import { demandTarget, holdNoteText, originalPending, originalView } from "./mediaState";
import { useMediaActions } from "./MediaActionsContext";
import { rcsAttachmentIndex } from "../rcs/rcsMediaState";
import { REACTION_HINT_IDS } from "../reactions/ReactionLayer";
import { MediaCaption } from "./MediaCaption";
import "./media.css";
import "./media-carousel.css";

export type MediaGridProps = {
  messages: GalleryMessage[];
  onOpen(item: { attachment: GalleryAttachment; message: GalleryMessage }): void;
  renderMessageMeta?(message: GalleryMessage): ReactNode;
  messageRef?(message: GalleryMessage): RefCallback<HTMLElement> | undefined;
  renderCaption?(message: GalleryMessage): ReactNode;
  /** The reply line above the photos, placed where the sender label goes. */
  renderReplyContext?(message: GalleryMessage): ReactNode;
  captionStyle?(message: GalleryMessage): CSSProperties | undefined;
  renderMessageNotice?(message: GalleryMessage): { id: string; content: ReactNode } | undefined;
  renderMessageAction?(message: GalleryMessage): ReactNode;
  hasMessageAction?(message: GalleryMessage): boolean;
  isMessagePending?(message: GalleryMessage): boolean;
  messageTitle?(message: GalleryMessage): string | undefined;
  senderRun?(group: MessageGroup): { label?: ReactNode; avatar?: ReactNode; gutter: boolean; ariaName?: string; start: boolean; end: boolean } | undefined;
  /** Whether a message can take a reaction; reactable slides and single tiles get the reaction hooks. */
  reactable?(message: GalleryMessage): boolean;
  /** Whether the message's bar offers Reply; decides the hint wording a reactable tile points at. */
  replyable?(message: GalleryMessage): boolean;
  /** Reaction badges for a media message, drawn over the photo (overlay placement). */
  renderBadges?(message: GalleryMessage): ReactNode;
};

/** The R hint a reactable tile points at: the "react or reply" wording only where the message's bar offers Reply. */
function reactionHintId(message: GalleryMessage, replyable: MediaGridProps["replyable"]): string {
  return replyable?.(message) ? REACTION_HINT_IDS.r.reply : REACTION_HINT_IDS.r.react;
}

function Carousel({ group, onOpen, messageTitle, reactable, replyable, renderBadges, frameActions }: { group: MessageGroup; onOpen: MediaGridProps["onOpen"]; messageTitle?: MediaGridProps["messageTitle"]; reactable?: MediaGridProps["reactable"]; replyable?: MediaGridProps["replyable"]; renderBadges?: MediaGridProps["renderBadges"]; frameActions: ReactNode }) {
  const carouselRef = useRef<HTMLDivElement>(null);
  const trackRef = useRef<HTMLDivElement>(null);
  const bodyRefs = useRef<Array<HTMLButtonElement | null>>([]);
  const slideRefs = useRef<Array<HTMLDivElement | null>>([]);
  const visibleSlideIndexes = useRef(new Set<number>());
  const [activeIndex, setActiveIndex] = useState(0);
  const [scrollState, setScrollState] = useState({ previous: false, next: false });
  const [groupSyncState, setGroupSyncState] = useState<SyncState>("idle");
  const groupControlFocused = useRef(false);
  const total = group.attachments.length;
  const pendingAttachments = group.attachments.filter(({ attachment }) => originalPending(attachment));
  const requestableAttachments = pendingAttachments.filter(({ attachment }) => originalView(attachment).phase === "held");
  const allHeld = total >= 2 && pendingAttachments.length === total;
  const previousAllHeld = useRef(allHeld);
  const holdNoteId = `media-group-hold-note-${group.id}`;
  const actions = useMediaActions();
  const bodyRefCallbacks = useMemo(() => Array.from({ length: total }, (_, index) => (element: HTMLButtonElement | null) => { bodyRefs.current[index] = element; }), [total]);
  const resetGeneration = useReturnedToHoldGeneration(group.attachments.map(({ attachment }) => ({ id: attachment.id, phase: originalView(attachment).phase })));
  const groupResetKey = `${group.attachments.map(({ attachment }) => attachment.id).join(",")}#${resetGeneration}`;
  useEffect(() => { if (resetGeneration) setGroupSyncState("idle"); }, [resetGeneration]);

  useEffect(() => {
    const track = trackRef.current;
    if (!track) return;
    let frame = 0;
    const updateScrollState = () => {
      cancelAnimationFrame(frame);
      frame = requestAnimationFrame(() => {
        const next = { previous: track.scrollLeft > 1, next: track.scrollLeft + track.clientWidth < track.scrollWidth - 1 };
        setScrollState((current) => current.previous === next.previous && current.next === next.next ? current : next);
      });
    };
    updateScrollState();
    track.addEventListener("scroll", updateScrollState, { passive: true });
    if (typeof ResizeObserver === "undefined") return () => {
      track.removeEventListener("scroll", updateScrollState);
      cancelAnimationFrame(frame);
    };
    const observer = new ResizeObserver(updateScrollState);
    observer.observe(track);
    return () => {
      track.removeEventListener("scroll", updateScrollState);
      observer.disconnect();
      cancelAnimationFrame(frame);
    };
  }, []);

  useEffect(() => {
    const track = trackRef.current;
    if (!track || typeof IntersectionObserver === "undefined") return;
    const observer = new IntersectionObserver((entries) => {
      for (const entry of entries) {
        const index = Number((entry.target as HTMLElement).dataset.slideIndex);
        if (entry.isIntersecting && entry.intersectionRatio >= 0.5) visibleSlideIndexes.current.add(index);
        else visibleSlideIndexes.current.delete(index);
      }
      const firstVisible = Math.min(...visibleSlideIndexes.current);
      if (Number.isFinite(firstVisible)) setActiveIndex(firstVisible);
    }, { root: track, threshold: [0.5] });
    slideRefs.current.forEach((slide) => slide && observer.observe(slide));
    return () => observer.disconnect();
  }, [total]);

  useLayoutEffect(() => {
    if (previousAllHeld.current && !allHeld && groupControlFocused.current) {
      const target = carouselRef.current?.querySelector<HTMLButtonElement>("[data-original-sync-button]") ?? bodyRefs.current.find(Boolean) ?? carouselRef.current;
      target?.focus();
    }
    previousAllHeld.current = allHeld;
    groupControlFocused.current = false;
  }, [allHeld]);

  const moveFocus = (index: number, direction: -1 | 1) => {
    for (let candidate = index + direction; candidate >= 0 && candidate < total; candidate += direction) {
      const target = bodyRefs.current[candidate];
      if (!target) continue;
      target.focus();
      target.scrollIntoView?.({ inline: "nearest", block: "nearest" });
      return true;
    }
    return false;
  };
  const scrollByPage = (direction: 1 | -1) => {
    const track = trackRef.current;
    if (!track) return;
    const reducedMotion = window.matchMedia?.("(prefers-reduced-motion: reduce)").matches;
    track.scrollBy({ left: direction * (track.clientWidth - 56), behavior: reducedMotion ? "auto" : "smooth" });
  };

  const noteState = groupSyncState === "requesting" ? "requesting" : requestableAttachments.length === 0 ? "queued" : groupSyncState;
  const groupStatus = holdNoteText(noteState, Boolean(actions?.canRequestMediaSync), pendingAttachments.find(({ attachment }) => attachment.error)?.attachment.error);
  const groupLabel = requestableAttachments.length ? `Sync ${requestableAttachments.length} images` : "Requested";
  return <><div data-media-frame={group.id}>{frameActions}<div ref={carouselRef} tabIndex={-1} data-media-carousel data-media-group={group.id} data-sync-owner={allHeld ? "group" : undefined} data-sync={groupSyncState} role="region" aria-roledescription="carousel" aria-label={`Images, ${total} total`} data-slide-count={total} data-has-peek={total >= 4 || undefined} data-can-scroll-prev={scrollState.previous || undefined} data-can-scroll-next={scrollState.next || undefined}>
    <div ref={trackRef} className="carousel-track">
      {group.attachments.map(({ attachment, message }, index) => <div key={`${message.id}:${attachment.rcsState ? rcsAttachmentIndex(message, attachment) : attachment.id}`} ref={(element) => { slideRefs.current[index] = element; }} data-media-slide data-media-attachment={attachment.id} data-media-message={message.id} data-reaction-ok={reactable?.(message) ? "" : undefined} data-reaction-message={reactable?.(message) ? message.id : undefined} aria-keyshortcuts={reactable?.(message) ? "R" : undefined} data-slide-index={index} role="group" aria-roledescription="slide" aria-label={`${index + 1} of ${total}`} title={messageTitle?.(message)}>
        <MediaTile attachment={attachment} message={message} variant="slide" describedBy={reactable?.(message) ? reactionHintId(message, replyable) : undefined} label={`Photo, ${index + 1} of ${total}`} onOpen={() => onOpen({ attachment, message })} suppressHeldControl={allHeld} prefetchIds={[group.attachments[index + 1] ? demandTarget(group.attachments[index + 1].attachment) : undefined]} bodyRef={bodyRefCallbacks[index]} onBodyKeyDown={(event) => {
          if (event.key === "ArrowLeft" && moveFocus(index, -1)) event.preventDefault();
          if (event.key === "ArrowRight" && moveFocus(index, 1)) event.preventDefault();
        }} />
        {renderBadges && group.attachments.findIndex((item) => item.message.id === message.id) === index && renderBadges(message)}
      </div>)}
    </div>
    {allHeld && <MediaSyncButton attachmentIds={(requestableAttachments.length ? requestableAttachments : pendingAttachments).map(({ attachment }) => attachment.id)} label={groupLabel} ariaLabel={`${groupLabel} using mobile data if needed`} retryAriaLabel={`Request again ${pendingAttachments.length} images using mobile data if needed`} describedBy={holdNoteId} initialState={requestableAttachments.length ? undefined : "queued"} resetKey={groupResetKey} className="carousel-sync" dataAttributes={{ "data-group-sync": group.id }} onFocus={() => { groupControlFocused.current = true; }} onBlur={() => { groupControlFocused.current = false; }} onStateChange={setGroupSyncState} />}
    {scrollState.previous && <button type="button" className="carousel-chevron carousel-chevron-previous" aria-label="Previous images" onClick={() => scrollByPage(-1)}><ChevronLeft size={18} aria-hidden="true" /></button>}
    {scrollState.next && <button type="button" className="carousel-chevron carousel-chevron-next" aria-label="Next images" onClick={() => scrollByPage(1)}><ChevronRight size={18} aria-hidden="true" /></button>}
    <span className="carousel-counter" aria-hidden="true">{activeIndex + 1} / {total}</span>
  </div></div>{allHeld && <p id={holdNoteId} data-group-hold-note aria-live="off"><WifiOff size={12} aria-hidden="true" />{groupStatus}</p>}</>;
}

function Group({ group, onOpen, renderMessageMeta, messageRef, renderCaption, renderReplyContext, captionStyle, renderMessageAction, renderMessageNotice, isMessagePending, messageTitle, senderRun, reactable, replyable, renderBadges }: { group: MessageGroup; onOpen: MediaGridProps["onOpen"]; renderMessageMeta?: MediaGridProps["renderMessageMeta"]; messageRef?: MediaGridProps["messageRef"]; renderCaption?: MediaGridProps["renderCaption"]; renderReplyContext?: MediaGridProps["renderReplyContext"]; captionStyle?: MediaGridProps["captionStyle"]; renderMessageNotice?: MediaGridProps["renderMessageNotice"]; renderMessageAction?: MediaGridProps["renderMessageAction"]; isMessagePending?: MediaGridProps["isMessagePending"]; messageTitle?: MediaGridProps["messageTitle"]; senderRun?: MediaGridProps["senderRun"]; reactable?: MediaGridProps["reactable"]; replyable?: MediaGridProps["replyable"]; renderBadges?: MediaGridProps["renderBadges"] }) {
  const finalMessage = group.messages.at(-1);
  const isGrouped = group.messages.length > 1 || group.attachments.length > 1;
  const onlyAttachment = group.attachments[0];
  const sender = senderRun?.(group);
  const imageLabel = `${group.attachments.length} image${group.attachments.length === 1 ? "" : "s"}`;
  // A single photo has no slide, so its bubble carries the reaction target.
  const singleReactable = group.messages.length === 1 && group.attachments.length === 1 && Boolean(reactable?.(group.messages[0]));
  const pending = Boolean(isMessagePending?.(group.messages[0]));
  const actions = group.messages.map((message) => <span key={message.id} data-media-message-action={message.id}>{renderMessageAction?.(message)}</span>);
  const notices = group.messages.map((message) => pending ? undefined : renderMessageNotice?.(message));
  const describedBy = notices.flatMap((notice) => notice ? [notice.id] : []).join(" ") || undefined;
  const article = <article className="message-bubble" data-media-bare={!pending || undefined} data-media-message-content={group.id} data-grouped={isGrouped || undefined} data-reaction-ok={singleReactable ? "" : undefined} data-reaction-message={singleReactable ? group.messages[0].id : undefined} aria-keyshortcuts={singleReactable ? "R" : undefined} data-sender={group.messages[0].sender} data-sender-address={group.messages[0].senderAddress} aria-label={sender?.ariaName ? `${imageLabel} from ${sender.ariaName}` : imageLabel} aria-describedby={describedBy} title={group.attachments.length === 1 && onlyAttachment ? messageTitle?.(onlyAttachment.message) : undefined}>
      {pending ? actions : <>
        {group.attachments.length === 1 && onlyAttachment ? <div data-media-frame={group.id}>{actions}<MediaTile attachment={onlyAttachment.attachment} message={onlyAttachment.message} variant="single" describedBy={singleReactable ? reactionHintId(onlyAttachment.message, replyable) : undefined} onOpen={() => onOpen(onlyAttachment)} />{group.messages.length === 1 && renderBadges?.(group.messages[0])}</div> : <Carousel group={group} onOpen={onOpen} messageTitle={messageTitle} reactable={reactable} replyable={replyable} renderBadges={renderBadges} frameActions={actions} />}
        {finalMessage && <MediaCaption messageId={finalMessage.id} sender={finalMessage.sender} body={finalMessage.body ? renderCaption?.(finalMessage) ?? finalMessage.body : undefined} subject={finalMessage.subject} toneStyle={finalMessage.sender === "other" ? captionStyle?.(finalMessage) : undefined} />}
      </>}
    </article>;
  return <div className={`message-row ${group.messages[0].sender}`} data-message-group={group.id} data-media-group={group.id} data-sender={group.messages[0].sender} data-sender-gutter={sender?.gutter ? "" : undefined} data-sender-run-start={sender?.start ? "" : undefined} data-sender-run-end={sender?.end ? "" : undefined}>
    {sender?.label}
    {group.messages[0].replyTo && renderReplyContext?.(group.messages[0])}
    {sender ? <div className="message-sender-line" data-sender-line>{sender.avatar ?? (sender.gutter && <span className="message-sender-gutter" aria-hidden="true" />)}{article}</div> : article}
    {group.messages.map((message, index) => <Fragment key={message.id}>{notices[index]?.content}<div ref={messageRef?.(message)} data-message-row={message.id}><div data-message-id={message.id} data-message-meta={message.id}>{renderMessageMeta?.(message)}</div></div></Fragment>)}
  </div>;
}

export function MediaGrid(props: MediaGridProps) {
  const groups = groupMessages(props.messages).flatMap((group) => group.messages.length > 1 && group.messages.some((message) => props.hasMessageAction?.(message)) ? group.messages.map((message) => ({ id: message.id, messages: [message], attachments: message.attachments.map((attachment) => ({ attachment, message })) })) : [group]);
  return <section data-media-message-grid>{groups.map((group) => <Group key={group.id} group={group} {...props} />)}</section>;
}
