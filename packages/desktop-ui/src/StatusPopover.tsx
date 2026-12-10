import type { ReactElement, ReactNode } from "react";
import { useEffect, useId, useRef, useState } from "react";

export type StatusTone = "neutral" | "ok" | "warning" | "error";
export type PanelStatus = { tone: StatusTone; summary: string; details: ReactNode };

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
