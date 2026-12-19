import type { KeyboardEvent, PointerEvent, ReactNode, RefObject } from "react";
import { useLayoutEffect, useRef, useState } from "react";
import { GripVertical, X } from "lucide-react";
import { RecipientChipInput, RecipientSuggestionsContext, type RecipientChip, type RecipientSuggestion } from "./RecipientChipInput";

export type RecipientPosition = { x: number; y: number };
export function isRecipientPosition(value: unknown): value is RecipientPosition {
  return typeof value === "object" && value !== null
    && Number.isFinite((value as RecipientPosition).x) && (value as RecipientPosition).x >= 0
    && Number.isFinite((value as RecipientPosition).y) && (value as RecipientPosition).y >= 0;
}
/** Pointer capture throws NotFoundError for inactive or synthetic pointer IDs. */
function isNotFoundDomError(error: unknown): boolean {
  return typeof error === "object" && error !== null && "name" in error
    && (error as { name?: unknown }).name === "NotFoundError";
}

function trySetPointerCapture(target: HTMLElement, pointerId: number): void {
  try {
    target.setPointerCapture?.(pointerId);
  } catch (error) {
    if (!isNotFoundDomError(error)) throw error;
  }
}

function tryReleasePointerCapture(target: HTMLElement, pointerId: number): void {
  if (typeof target.hasPointerCapture === "function" && !target.hasPointerCapture(pointerId)) {
    return;
  }
  try {
    target.releasePointerCapture?.(pointerId);
  } catch (error) {
    if (!isNotFoundDomError(error)) throw error;
  }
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
    trySetPointerCapture(event.currentTarget, event.pointerId);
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
    tryReleasePointerCapture(event.currentTarget, event.pointerId);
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
