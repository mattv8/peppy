import { canonicalRecipientAddress } from "@peppy/desktop-ui";
import type { Draft } from "../bridge/bridge";

export type DraftContent = Pick<
  Draft,
  "text" | "recipientIds" | "attachmentIds" | "gatewayId" | "simId" | "groupName"
>;

/** Local key for a new-recipient draft that has no native draft/conversation ID yet. */
export const NEW_DRAFT_PREFIX = "new:";
export const isLocalDraftKey = (key: string) => key.startsWith(NEW_DRAFT_PREFIX);
export const REVIEW_MESSAGE = "Draft changed in another window. Review the retained text before sending.";
export const DELETED_MESSAGE = "This draft was deleted or moved elsewhere.";
export const SEND_MESSAGE = "A send is in progress; your edits are kept and saved afterwards.";
export type ReviewOutcome = { ok: false; error: string; reviewRequired: true; key?: string };

export type DraftSlot = {
  /** Conversation ID once known, otherwise a `new:` local key. */
  key: string;
  /** Native identity; empty strings ask the host to create the draft (and conversation). */
  id: string;
  conversationId: string;
  /** Last revision acknowledged by the host; used as the CAS `expectedRevision`. */
  revision: string;
  content: DraftContent;
  /** Local edit counter, and the newest edit the host has acknowledged. */
  generation: number;
  savedGeneration: number;
  error?: { message: string; code?: string };
  /** While a send is in flight, saves are deferred so they cannot race the atomic send/clear. */
  held: boolean;
  queue: Promise<unknown>;
  /** The current persist and, at most, one coalesced follow-up persist. */
  saving?: boolean;
  pendingSave?: Promise<SaveOutcome>;
  /** Last host version successfully acknowledged for safe stale-save reconciliation. */
  acknowledgedContent: DraftContent;
  acknowledgedAt: number;
  /** Captions recovered into this surviving local slot, keyed by their source attachment. */
  recoveredCaptionSources: Set<string>;
  /**
   * Identity of this local slot while it holds no stored draft. It survives the first save and merges that move the slot, and
   * changes when a host draft takes the slot over (see takeOver). Stored drafts are identified by their host id instead.
   */
  identity: string;
};

/**
 * What a reply selection is bound to. A stored draft is named by its host id, which survives merges and slot re-creation;
 * an unstored draft is named by its slot identity, which changes when a host draft takes that slot over.
 */
export type DraftIdentity = { slot: string; draftId: string };
export const draftIdentityOf = (slot: DraftSlot): DraftIdentity => ({ slot: slot.identity, draftId: slot.id });

/** A failed outcome from `flushAll` carries the resolved key of the draft that failed, which may be offscreen. */
export type SaveOutcome = { ok: true } | { ok: false; error: string; code?: string; reviewRequired?: true; key?: string };
export type DraftSaveState = "idle" | "saving" | "failed";
export type DraftNoticeEvent = "remote-update" | "replaced" | "moved" | "save-failed" | "saved";

/** What one persist attempt submitted, and the destination keys that held content when it was submitted (see contributingKeys). */
export type SubmittedMove = {
  generation: number;
  submitted: DraftContent;
  acknowledged: DraftContent;
  contributing: Set<string>;
};

export type UndoVersion = {
  content: DraftContent;
  generation: number;
  reviewedId: string;
  reviewedRevision: string;
  reviewedContent: DraftContent;
};

export const blankContent = (): DraftContent => ({
  text: "",
  recipientIds: [],
  attachmentIds: [],
});
export const contentOf = (draft: Draft): DraftContent => ({
  text: draft.text,
  recipientIds: draft.recipientIds,
  attachmentIds: draft.attachmentIds,
  gatewayId: draft.gatewayId,
  simId: draft.simId,
  groupName: draft.groupName,
});
export const isDirty = (slot: DraftSlot) => slot.generation > slot.savedGeneration;
export const sameDraftContent = (left: DraftContent, right: DraftContent) =>
  left.text === right.text && left.groupName === right.groupName && sameStructure(left, right);
/** Authored text, group name and attachments only; host recipient formatting is not a local edit. */
export const sameAuthoredContent = (left: DraftContent, right: DraftContent) =>
  left.text === right.text && left.groupName === right.groupName && sameAttachments(left, right);
export const sameAttachments = (left: DraftContent, right: DraftContent) =>
  left.attachmentIds.join("\u0000") === right.attachmentIds.join("\u0000");
export const sameStructure = (left: DraftContent, right: DraftContent) =>
  left.gatewayId === right.gatewayId &&
  left.simId === right.simId &&
  sameRecipients(left, right) &&
  sameAttachments(left, right);
/** The canonical recipient set: order, formatting and duplicates ignored. Used for the own-move decision only. */
export const recipientSetKey = (recipientIds: string[]) =>
  [...new Set(recipientIds.map(id => canonicalRecipientAddress(id)).filter(Boolean))].sort().join("\n");
export const revisionAtLeast = (revision: string, floor: string) => {
  try {
    return BigInt(revision) >= BigInt(floor);
  } catch {
    return false;
  }
};
export const sameRecipients = (left: DraftContent, right: DraftContent) =>
  left.recipientIds.join("\u0000") === right.recipientIds.join("\u0000");
export const shouldConfirmPostFlushDelete = (
  requestedKey: string,
  currentKey: string,
  currentContent: DraftContent,
  hadContent: boolean,
  confirmedKey: string | null,
) =>
  Boolean(currentContent.text || currentContent.attachmentIds.length) &&
  (!hadContent || currentKey !== requestedKey) &&
  confirmedKey !== currentKey;

/** A slot's landing for a host draft: "keep" when identity or revision differs, "dirty" when it holds unsaved edits, else "install". */
export function landingOf(landing: DraftSlot, host: Draft): "install" | "dirty" | "keep" {
  if (landing.id && (landing.id !== host.id || !revisionAtLeast(host.revision, landing.revision))) return "keep";
  return isDirty(landing) ? "dirty" : "install";
}

/**
 * Whether an intent call's response may replace a slot that changed during the call. A host refresh can apply the
 * draft's new revision before the response arrives, and the response carries that same revision, so for the same draft
 * equal counts as adoptable; an older response does not. shouldAdopt stays strict for its other callers.
 */
export function acceptsIntentResponse(target: DraftSlot, draft: Draft): boolean {
  if (!target.id || draft.id !== target.id) return true;
  return revisionAtLeast(draft.revision, target.revision);
}

/**
 * How a move's destination relates to the reply. "equivalent": the exact reply already applied there. "review": another
 * draft holds the destination, or the same draft is strictly newer there than the reply. "replace": no draft, an older
 * one, or the reply's own revision with other content (the host's answer for that revision, adopted with review).
 */
export function destinationOrder(destination: DraftSlot, saved: Draft): "equivalent" | "replace" | "review" {
  if (!destination.id) return "replace";
  if (destination.id !== saved.id) return "review";
  if (destination.revision === saved.revision) return sameDraftContent(destination.acknowledgedContent, contentOf(saved)) ? "equivalent" : "replace";
  return revisionAtLeast(destination.revision, saved.revision) ? "review" : "replace";
}

export function shouldAdopt(slot: Pick<DraftSlot, "id" | "revision">, incoming: Draft): boolean {
  if (slot.id !== incoming.id) return true;
  try {
    return BigInt(incoming.revision) > BigInt(slot.revision);
  } catch {
    return false;
  }
}

export function isObsoleteRead(slot: DraftSlot, draft: Draft | undefined, readAt: number | undefined): boolean {
  return readAt !== undefined && readAt < slot.acknowledgedAt && (!draft || draft.id !== slot.id);
}

export function hasRecoverableContent(draft: Draft) {
  const content = contentOf(draft);
  return Boolean(content.text || content.attachmentIds.length || content.recipientIds.length);
}
