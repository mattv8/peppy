import type { ReactElement } from "react";
import { CircleX, TriangleAlert, X } from "@peppy/desktop-ui";

export type CancelSendControlProps = {
  messageId: string;
  onCancel: () => void;
  disabled?: boolean;
};

export function CancelSendControl({ messageId, onCancel, disabled }: CancelSendControlProps): ReactElement {
  return (
    <button
      type="button"
      data-message-cancel={messageId}
      aria-label="Cancel send and remove message"
      disabled={disabled}
      onClick={onCancel}
    >
      <X size={14} aria-hidden />
    </button>
  );
}

export function SendCancellationPending({ messageId, waitingForPhone }: {
  messageId: string;
  waitingForPhone?: boolean;
}): ReactElement {
  return (
    <div data-message-cancellation={messageId} role="status" aria-atomic="true" tabIndex={-1}>
      <span>Cancelling…</span>
      {waitingForPhone && <span>Waiting for phone</span>}
    </div>
  );
}

type CancellationOutcome = "too-late" | "failed" | "unknown";

export function SendCancellationNotice({ id, messageId, outcome }: {
  id: string;
  messageId: string;
  outcome: CancellationOutcome;
}): ReactElement {
  const warning = outcome === "unknown";
  const text = outcome === "too-late" ? "Cancellation was too late."
    : warning ? "Cancellation status is unknown." : "Could not request cancellation.";
  return (
    <p id={id} className="message-cancellation-notice" data-message-cancellation-notice={messageId} data-cancellation-tone={warning ? "warning" : "error"} role="status">
      {warning && <TriangleAlert size={10} aria-hidden />}{text}{!warning && <CircleX size={12} aria-hidden />}
    </p>
  );
}
