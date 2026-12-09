import { peppyCopy } from "../generated/peppyCopy";
import { fillCopy } from "../group/groupCopy";

export type DraftNoticeKind =
  | "save-failed"
  | "stale-send"
  | "send-failed"
  | "send-unconfirmed"
  | "send-review"
  | "attachment-feedback"
  | "moved"
  | "returned"
  | "close-refused"
  | "close-review"
  | "remote-update"
  | "replaced"
  | "saved"
  | "saving"
  | "loading";

export type DraftNoticeTone = "neutral" | "warning" | "error";
export type DraftNoticeAction = "retry" | "save-new" | "discard-local" | "undo" | "copy";

export type DraftNoticeView = {
  kind: DraftNoticeKind;
  message: string;
  tone: DraftNoticeTone;
  role: "alert" | "status";
  errorCode?: string;
  action?: DraftNoticeAction;
  secondaryAction?: "discard-local";
  durationMs?: number;
};

// Recovery flags are read only for recovery notices and stale sends.
// Undo wins when both are set; Copy text is offered only for retained text
// that cannot be undone, such as a structural catch-up that changed recipients.
type DraftNoticeBase = {
  sequence: number;
  detail?: string;
  errorCode?: string;
  undoAvailable?: boolean;
  retainedTextAvailable?: boolean;
};

type DetailedDraftNoticeKind = "send-failed" | "send-unconfirmed" | "send-review" | "moved" | "returned" | "close-refused" | "attachment-feedback";
export type DraftNoticeCandidate =
  | (Omit<DraftNoticeBase, "detail"> & { kind: DetailedDraftNoticeKind; detail: string })
  | (DraftNoticeBase & { kind: Exclude<DraftNoticeKind, DetailedDraftNoticeKind> });

const SAVED_DURATION_MS = 2000;
const REMOTE_UPDATE_DURATION_MS = 4000;
const MOVED_DURATION_MS = 5000;
const REPLACED_DURATION_MS = 6000;

// Lower rank wins. Equal ranks fall back to the newest sequence.
const PRIORITY_RANK: Record<DraftNoticeKind, number> = {
  "save-failed": 0,
  "stale-send": 1,
  "send-failed": 2,
  "send-unconfirmed": 2,
  "send-review": 5,
  "attachment-feedback": 2,
  moved: 3,
  returned: 3,
  "close-review": 3,
  /* Below a real send review (5): a refused close never hides the send review, and is shown when no send review is. */
  "close-refused": 6,
  "remote-update": 4,
  replaced: 4,
  saved: 5,
  saving: 6,
  loading: 7,
};

export function selectDraftNotice(candidates: readonly DraftNoticeCandidate[]): DraftNoticeView | undefined {
  let winner: DraftNoticeCandidate | undefined;
  for (const candidate of candidates) {
    if (!winner || outranks(candidate, winner)) winner = candidate;
  }
  return winner && draftNoticeView(winner);
}

export function draftNoticeView(candidate: DraftNoticeCandidate): DraftNoticeView {
  switch (candidate.kind) {
    case "save-failed":
      if (candidate.errorCode === "send-clear-conflict")
        return {
          kind: candidate.kind,
          errorCode: candidate.errorCode,
          message: "Your unsaved content is kept in this window. To reload the saved version, discard local changes.",
          tone: "error",
          role: "alert",
          secondaryAction: "discard-local",
        };
      if (candidate.errorCode === "not-found")
        return {
          kind: candidate.kind,
          errorCode: candidate.errorCode,
          message: "This draft no longer exists. Your text is kept. Save as new draft to unblock sending and closing.",
          tone: "error",
          role: "alert",
          action: "save-new",
          secondaryAction: "discard-local",
        };
      return {
        kind: candidate.kind,
        message: candidate.detail ?? "Error saving draft.",
        tone: "error",
        role: "alert",
        action: "retry",
      };
    case "stale-send":
      return {
        kind: candidate.kind,
        message: "Not sent. This draft changed in another window. Review it, then send again.",
        tone: "warning",
        role: "alert",
        ...recoveryAction(candidate),
      };
    case "send-failed":
      return { kind: candidate.kind, message: candidate.detail.startsWith("Not sent: ") ? candidate.detail : `Not sent: ${candidate.detail}`, tone: "error", role: "alert" };
    case "send-unconfirmed":
    case "send-review":
      return { kind: candidate.kind, message: candidate.detail, tone: "warning", role: "alert" };
    case "attachment-feedback":
      return { kind: candidate.kind, message: candidate.detail ?? "Couldn’t add pasted image.", tone: "warning", role: "alert" };
    case "moved":
      return {
        kind: candidate.kind,
        message: `Draft added to your existing conversation with ${candidate.detail}.`,
        tone: "neutral",
        role: "status",
        durationMs: MOVED_DURATION_MS,
        ...recoveryAction(candidate),
      };
    /* A return's own line. A quiet return times out (the App times non-persistent notices); a review the user must act on is persistent and never times out. */
    case "returned":
      return {
        kind: candidate.kind,
        message: fillCopy(peppyCopy.group_add_people_returned_notice, { name: candidate.detail }),
        tone: "neutral",
        role: "status",
        ...recoveryAction(candidate),
      };
    /* A refused close: the message is the candidate's own text, and a warning alert. */
    case "close-refused":
      return { kind: candidate.kind, message: candidate.detail, tone: "warning", role: "alert" };
    /* A reviewed close that is not a return. Neutral: nothing was sent, so the send-failure wording does not apply. */
    case "close-review":
      return {
        kind: candidate.kind,
        message: peppyCopy.recipient_panel_close_review,
        tone: "neutral",
        role: "status",
        ...recoveryAction(candidate),
      };
    case "remote-update":
      return {
        kind: candidate.kind,
        message: "Updated from another window.",
        tone: "neutral",
        role: "status",
        durationMs: REMOTE_UPDATE_DURATION_MS,
        ...recoveryAction(candidate),
      };
    case "replaced":
      return {
        kind: candidate.kind,
        message: "Replaced text from another window.",
        tone: "neutral",
        role: "status",
        durationMs: REPLACED_DURATION_MS,
        ...recoveryAction(candidate),
      };
    case "saved":
      return { kind: candidate.kind, message: "Draft saved.", tone: "neutral", role: "status", durationMs: SAVED_DURATION_MS };
    case "saving":
      return { kind: candidate.kind, message: "Saving…", tone: "neutral", role: "status" };
    case "loading":
      return { kind: candidate.kind, message: "Loading draft…", tone: "neutral", role: "status" };
  }
}

function recoveryAction(candidate: DraftNoticeCandidate): { action?: DraftNoticeAction } {
  if (candidate.kind !== "stale-send" && candidate.undoAvailable) return { action: "undo" };
  if (candidate.retainedTextAvailable) return { action: "copy" };
  return {};
}

function outranks(candidate: DraftNoticeCandidate, current: DraftNoticeCandidate): boolean {
  const rankDifference = PRIORITY_RANK[candidate.kind] - PRIORITY_RANK[current.kind];
  return rankDifference < 0 || (rankDifference === 0 && candidate.sequence > current.sequence);
}
