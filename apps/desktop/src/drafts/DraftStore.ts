import { canonicalRecipientAddress } from "@peppy/desktop-ui";
import { bridge, type Draft, type DraftInput } from "../bridge/bridge";
import { errorCode, errorDetail, errorText } from "../bridge/bridgeErrors";

export type DraftContent = Pick<
  Draft,
  "text" | "recipientIds" | "attachmentIds" | "gatewayId" | "simId" | "groupName"
>;

/** Local key for a new-recipient draft that has no native draft/conversation ID yet. */
const NEW_DRAFT_PREFIX = "new:";
export const isLocalDraftKey = (key: string) => key.startsWith(NEW_DRAFT_PREFIX);
const REVIEW_MESSAGE = "Draft changed in another window. Review the retained text before sending.";
const DELETED_MESSAGE = "This draft was deleted or moved elsewhere.";
const SEND_MESSAGE = "A send is in progress; your edits are kept and saved afterwards.";
type ReviewOutcome = { ok: false; error: string; reviewRequired: true; key?: string };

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
type SubmittedMove = {
  generation: number;
  submitted: DraftContent;
  acknowledged: DraftContent;
  contributing: Set<string>;
};

type UndoVersion = {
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
const contentOf = (draft: Draft): DraftContent => ({
  text: draft.text,
  recipientIds: draft.recipientIds,
  attachmentIds: draft.attachmentIds,
  gatewayId: draft.gatewayId,
  simId: draft.simId,
  groupName: draft.groupName,
});
export const isDirty = (slot: DraftSlot) => slot.generation > slot.savedGeneration;
const sameDraftContent = (left: DraftContent, right: DraftContent) =>
  left.text === right.text && left.groupName === right.groupName && sameStructure(left, right);
/** Authored text, group name and attachments only; host recipient formatting is not a local edit. */
const sameAuthoredContent = (left: DraftContent, right: DraftContent) =>
  left.text === right.text && left.groupName === right.groupName && sameAttachments(left, right);
const sameAttachments = (left: DraftContent, right: DraftContent) =>
  left.attachmentIds.join("\u0000") === right.attachmentIds.join("\u0000");
const sameStructure = (left: DraftContent, right: DraftContent) =>
  left.gatewayId === right.gatewayId &&
  left.simId === right.simId &&
  sameRecipients(left, right) &&
  sameAttachments(left, right);
/** The canonical recipient set: order, formatting and duplicates ignored. Used for the own-move decision only. */
const recipientSetKey = (recipientIds: string[]) =>
  [...new Set(recipientIds.map(id => canonicalRecipientAddress(id)).filter(Boolean))].sort().join("\n");
const revisionAtLeast = (revision: string, floor: string) => {
  try {
    return BigInt(revision) >= BigInt(floor);
  } catch {
    return false;
  }
};
const sameRecipients = (left: DraftContent, right: DraftContent) =>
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

export type DraftStoreEvents = {
  changed(): void;
  rekeyed(from: string, to: string): void;
  notice?(key: string, event: DraftNoticeEvent): void;
};

/**
 * Per-conversation draft state with serialized CAS saves. A failed save keeps the local edits
 * dirty with an error; callers that must not lose content (send, close) flush and check the
 * outcome. Host snapshots never overwrite dirty or held drafts.
 */
export class DraftStore {
  private slots = new Map<string, DraftSlot>();
  private unconfirmedSuccessors = new WeakMap<DraftSlot, { id: string; revision: string; clearRevision?: string }>();
  /** A slot a quiet own move folded into a destination that still has its own write in flight; see settleFolded. */
  private foldedInto = new WeakMap<DraftSlot, DraftSlot>();
  /** Sources whose return is in flight, from the reservation through the reply's landing. A fold of one of them routes its queued saves to the survivor. */
  private returningSlots = new WeakSet<DraftSlot>();
  /** Destinations reserved by a return in flight, keyed by conversation: ordinary writes to them wait until it settles. */
  private returnGates = new Map<string, { settled: Promise<void>; release: () => void }>();
  private aliases = new Map<string, string>();
  private tombstones = new Set<string>();
  private retiredDraftIds = new Map<string, { conversationId: string; revision: string }>();
  private hydrated = new Set<string>();
  private bufferedAuthoritative = new Map<string, Draft>();
  private undoVersions = new Map<string, UndoVersion>();
  /** Copy-only local content displaced by a remote structural change or move. */
  private retainedVersions = new Map<string, DraftContent[]>();
  private reviewRequired = new Set<string>();
  private pendingSentVerification = new Map<string, number>();
  private recoverySaves = new Map<string, Promise<SaveOutcome>>();
  private saveStates = new Map<string, DraftSaveState>();
  private newCount = 0;
  private identitySequence = 0;
  private sessionGeneration = 0;
  private acknowledgementCounter = 0;
  private displacedDraftIds = new Map<string, Set<string>>();

  constructor(
    private readonly persist: (input: DraftInput) => Promise<Draft>,
    private readonly events: DraftStoreEvents,
    private readonly loadDraft: (conversationId: string) => Promise<Draft | undefined> = async () => undefined,
  ) {}

  /** Capture before a snapshot request; older marks cannot clear or replace a subsequently acknowledged identity. */
  mark(): number {
    return this.acknowledgementCounter;
  }

  /** Follows `new:` keys to the conversation ID the host assigned. */
  resolve(key: string): string {
    let current = key;
    for (
      let next = this.aliases.get(current);
      next !== undefined;
      next = this.aliases.get(current)
    )
      current = next;
    return current;
  }

  get(key: string): DraftSlot | undefined {
    return this.slots.get(this.resolve(key));
  }

  /** The identity of the draft a key resolves to, or undefined when no slot exists. See DraftIdentity. */
  identityOf(key: string): DraftIdentity | undefined {
    const slot = this.get(key);
    return slot && draftIdentityOf(slot);
  }

  /** Like identityOf, but creates the slot when it is absent, so a selection made now has an identity to match later. */
  ensureIdentity(key: string): DraftIdentity {
    return draftIdentityOf(this.ensure(key));
  }

  isHydrated(key: string): boolean {
    const slot = this.get(key);
    return Boolean(slot && (isLocalDraftKey(slot.key) || this.hydrated.has(slot.conversationId)));
  }

  saveState(key: string): DraftSaveState {
    return this.saveStates.get(this.resolve(key)) ?? "idle";
  }

  clearUndo(key: string): void {
    const resolved = this.resolve(key);
    this.undoVersions.delete(resolved);
    this.retainedVersions.delete(resolved);
  }

  acknowledgeReview(key: string): void {
    this.reviewRequired.delete(this.resolve(key));
  }

  /**
   * Settles a stale send for review. The caller has already loaded `host`; this method never loads,
   * sends, or writes. The supplied copies are kept copy-only and undo is dropped. A present host is
   * adopted for review; an absent host keeps the local slot, fails as not-found, and is not recreated.
   * Failures carry the resolved key so the caller can point at the affected draft.
   */
  reconcileForReview(key: string, host: Draft | undefined, retained: DraftContent[]): SaveOutcome {
    const resolved = this.resolve(key);
    for (const content of retained) this.retainCopy(resolved, content);
    this.undoVersions.delete(resolved);
    this.pendingSentVerification.delete(resolved);
    const slot = this.slots.get(resolved) ?? (host && !this.tombstones.has(resolved) ? this.ensure(resolved) : undefined);
    if (!slot || this.tombstones.has(resolved)) {
      this.events.changed();
      return { ok: false, error: "Draft no longer exists.", key: resolved };
    }
    slot.held = false;
    if (!host) {
      slot.error = { message: "Draft no longer exists.", code: "not-found" };
      this.reviewRequired.add(slot.key);
      this.saveStates.set(slot.key, "failed");
      this.events.notice?.(slot.key, "save-failed");
      this.events.changed();
      return { ok: false, error: "Draft no longer exists.", key: slot.key };
    }
    const event = host.conversationId === slot.conversationId ? "remote-update" : "moved";
    if (this.adoptHost(slot, host, event)) {
      this.events.changed();
      const outcome = this.reviewOutcome(slot);
      return { ...outcome, key: slot.key };
    }
    const message = "Draft was moved to a conversation with unsaved edits. Your text is kept for copying.";
    slot.error = { message, code: "moved" };
    this.reviewRequired.add(slot.key);
    this.saveStates.set(slot.key, "failed");
    this.events.changed();
    return { ok: false, error: message, key: slot.key };
  }

  hasUndo(key: string): boolean {
    const slot = this.get(key);
    const undo = this.undoVersions.get(this.resolve(key));
    return Boolean(slot && undo && undo.generation === slot.generation && sameRecipients(slot.content, undo.content));
  }

  retainedText(key: string): string | undefined {
    return this.retainedTexts(key).join("\n\n--- retained draft ---\n\n") || this.undoVersions.get(this.resolve(key))?.content.text;
  }

  retainedTexts(key: string): string[] {
    return (this.retainedVersions.get(this.resolve(key)) ?? []).map(version => version.text);
  }

  reset(): void {
    this.sessionGeneration += 1;
    this.slots.clear();
    this.aliases.clear();
    this.tombstones.clear();
    this.retiredDraftIds.clear();
    this.displacedDraftIds.clear();
    this.hydrated.clear();
    this.bufferedAuthoritative.clear();
    this.undoVersions.clear();
    this.retainedVersions.clear();
    this.pendingSentVerification.clear();
    this.recoverySaves.clear();
    this.reviewRequired.clear();
    for (const gate of this.returnGates.values()) gate.release();
    this.returnGates.clear();
    this.saveStates.clear();
    this.events.changed();
  }

  retry(key: string): Promise<SaveOutcome> {
    const slot = this.get(key);
    if (!slot) return Promise.resolve({ ok: false, error: "This draft was deleted or moved elsewhere." });
    if (slot.error?.code === "not-found" || slot.error?.code === "send-clear-conflict")
      return Promise.resolve({ ok: false, error: slot.error.message });
    slot.error = undefined;
    if (this.pendingSentVerification.has(slot.key)) return this.verifySentRevision(slot, this.pendingSentVerification.get(slot.key)!);
    if (!isDirty(slot)) {
      this.saveStates.set(slot.key, "idle");
      this.events.changed();
      return Promise.resolve({ ok: true });
    }
    return this.enqueue(slot);
  }

  /** Explicitly creates a replacement for a draft the host has deleted, preserving local content. */
  saveAsNew(key: string): Promise<SaveOutcome> {
    const slot = this.get(key);
    if (!slot) return Promise.resolve({ ok: false, error: "This draft was deleted or moved elsewhere." });
    const pending = this.recoverySaves.get(slot.key);
    if (pending) return pending;
    if (slot.error?.code !== "not-found") return Promise.resolve({ ok: false, error: slot.error?.message ?? "Draft recovery is unavailable." });

    const recoveryKey = slot.key;
    const session = this.sessionGeneration;
    const recovery = this.afterQueue(slot).then(() => this.saveAsNewRecovery(slot, session));
    this.recoverySaves.set(recoveryKey, recovery);
    slot.queue = recovery.catch(() => undefined);
    void recovery.finally(() => {
      if (this.recoverySaves.get(recoveryKey) === recovery) this.recoverySaves.delete(recoveryKey);
    });
    return recovery;
  }

  /** Explicitly removes only this window's unrecoverable local state; it never writes to the host. */
  discardLocalChanges(key: string): boolean {
    const slot = this.get(key);
    if (!slot || (slot.error?.code !== "not-found" && slot.error?.code !== "send-clear-conflict") || this.recoverySaves.has(slot.key)) return false;
    const conflict = slot.error.code === "send-clear-conflict";
    if (slot.id) this.retireIdentity(slot);
    this.slots.delete(slot.key);
    this.hydrated.delete(slot.conversationId);
    const undo = this.undoVersions.get(slot.key);
    if (conflict && undo) this.retainCopy(slot.key, undo.content);
    this.undoVersions.delete(slot.key);
    if (!conflict) this.retainedVersions.delete(slot.key);
    this.reviewRequired.delete(slot.key);
    this.pendingSentVerification.delete(slot.key);
    this.saveStates.delete(slot.key);
    this.recoverySaves.delete(slot.key);
    this.events.changed();
    return true;
  }

  async undo(key: string): Promise<SaveOutcome> {
    const slot = this.get(key);
    const resolved = this.resolve(key);
    const undo = this.undoVersions.get(resolved);
    if (!slot || !undo) return { ok: false, error: "No retained draft text is available." };
    if (!sameRecipients(slot.content, undo.content))
      return { ok: false, error: "Draft recipients changed; local text is kept for copying." };
    const generation = slot.generation;
    const session = this.sessionGeneration;
    const slotKey = slot.key;
    let current: Draft | undefined;
    try {
      current = await this.loadDraft(slot.conversationId);
    } catch (error) {
      if (!this.isCurrent(slot, slotKey, session)) return { ok: true };
      return { ok: false, error: errorText(error) };
    }
    if (!this.isCurrent(slot, slotKey, session)) return { ok: true };
    if (
      !current ||
      current.id !== undo.reviewedId ||
      current.revision !== undo.reviewedRevision ||
      !sameDraftContent(contentOf(current), undo.reviewedContent) ||
      slot.generation !== generation
    )
      return { ok: false, error: "Draft structure changed; local text is kept for review." };
    slot.content = { ...slot.content, text: undo.content.text };
    slot.generation += 1;
    this.undoVersions.delete(slot.key);
    this.events.changed();
    return this.enqueue(slot);
  }

  localDrafts(): DraftSlot[] {
    return [...this.slots.values()].filter((slot) => isLocalDraftKey(slot.key));
  }

  conflictedDrafts(): DraftSlot[] {
    return [...this.slots.values()].filter((slot) => isDirty(slot) && slot.error?.code === "send-clear-conflict");
  }

  /** Starts a draft; the host assigns both IDs on save. */
  createNew(recipient?: string): { key: string; saved: Promise<SaveOutcome> } {
    const key = `${NEW_DRAFT_PREFIX}${++this.newCount}`;
    this.ensure(key);
    return { key, saved: this.edit(key, { recipientIds: recipient ? [recipient] : [] }) };
  }

  edit(key: string, patch: Partial<DraftContent>): Promise<SaveOutcome> {
    const resolved = this.resolve(key);
    if (this.tombstones.has(key) || this.tombstones.has(resolved))
      return Promise.resolve({ ok: false, error: "This draft was deleted or moved elsewhere." });
    const slot = this.ensure(key);
    this.undoVersions.delete(slot.key);
    slot.content = { ...slot.content, ...patch };
    if (!slot.content.text && !slot.content.attachmentIds.length) slot.recoveredCaptionSources.clear();
    slot.generation += 1;
    this.events.changed();
    if (slot.error?.code === "not-found" || slot.error?.code === "send-clear-conflict")
      return Promise.resolve({ ok: false, error: slot.error.message });
    this.reviewRequired.delete(slot.key);
    return this.enqueue(slot);
  }

  /** Installs eligible media recovery as a local draft edit; it never sends. */
  recoverRcsContent(key: string, sourceIdentity: string, recovery: { caption?: string; attachmentIds: string[] }): Promise<SaveOutcome> {
    const resolved = this.resolve(key);
    if (this.tombstones.has(key) || this.tombstones.has(resolved))
      return Promise.resolve({ ok: false, error: "This draft was deleted or moved elsewhere." });
    const slot = this.ensure(key);
    const addCaption = Boolean(recovery.caption) && !slot.recoveredCaptionSources.has(sourceIdentity);
    const attachmentIds = [...slot.content.attachmentIds, ...recovery.attachmentIds.filter(id => !slot.content.attachmentIds.includes(id))];
    if (!addCaption && attachmentIds.length === slot.content.attachmentIds.length) return Promise.resolve({ ok: true });
    if (addCaption) slot.recoveredCaptionSources.add(sourceIdentity);
    const text = addCaption ? [recovery.caption, slot.content.text].filter(Boolean).join("\n") : slot.content.text;
    return this.edit(resolved, { text, attachmentIds });
  }

  /** Applies a snapshot and records hydration; readAt is its pre-request mark, or omitted for unordered input. */
  adopt(conversationId: string, draft: Draft | undefined, readAt?: number) {
    if (this.tombstones.has(conversationId)) return;
    const firstHydration = !this.hydrated.has(conversationId);
    this.hydrated.add(conversationId);
    const existing = this.get(conversationId);
    if (existing && this.isObsoleteRead(existing, draft, readAt)) return;
    const slot = existing ?? this.ensure(conversationId);
    const buffered = this.bufferedAuthoritative.get(conversationId);
    if (buffered && draft && buffered.id === draft.id && this.shouldAdopt(draft, buffered)) draft = buffered;
    if (buffered && (!draft || buffered.id !== draft.id)) void this.verifyBufferedIdentity(conversationId, draft);
    this.bufferedAuthoritative.delete(conversationId);
    if (draft && this.isRetiredInConversation(draft)) return;
    if (slot && (isDirty(slot) || slot.held)) {
      if (!firstHydration) return;
      if (draft && this.hasRecoverableContent(draft) && !sameDraftContent(slot.content, contentOf(draft))) {
        this.retainCopy(slot.key, contentOf(draft));
        this.reviewRequired.add(slot.key);
        slot.error = { message: "A stored draft conflicts with local edits. Review both versions before saving.", code: "stale-draft" };
        this.events.changed();
        return;
      }
      if (draft && !slot.id) {
        this.installIdentity(slot, draft);
        slot.acknowledgedContent = contentOf(draft);
      }
      if (!slot.held && !slot.error) void this.enqueue(slot);
      return;
    }
    if (draft) {
      const target = slot;
      if (!this.shouldAdopt(target, draft)) return;
      const changed = !sameDraftContent(target.content, contentOf(draft));
      this.takeOver(target, draft.id);
      Object.assign(target, {
        id: draft.id,
        conversationId: draft.conversationId,
        revision: draft.revision,
        content: contentOf(draft),
        error: undefined,
        acknowledgedContent: contentOf(draft),
      });
      if (changed) target.recoveredCaptionSources.clear();
    } else {
      this.takeOver(slot, "");
      Object.assign(slot, {
        id: "",
        revision: "0",
        content: blankContent(),
        error: undefined,
        acknowledgedContent: blankContent(),
      });
      slot.recoveredCaptionSources.clear();
    }
    this.events.changed();
  }

  /** Applies a draft event or snapshot; readAt is its pre-request mark, or omitted for unordered input. */
  applyAuthoritative(draft: Draft, readAt?: number): void {
    this.applyAuthoritativeDraft(draft, readAt, false);
  }

  private applyAuthoritativeDraft(draft: Draft, readAt: number | undefined, acknowledged: boolean): void {
    if (this.tombstones.has(draft.conversationId) || this.isRetiredInConversation(draft)) return;
    const slot = this.get(draft.conversationId);
    if (slot && this.isObsoleteRead(slot, draft, readAt)) return;
    if (!this.hydrated.has(draft.conversationId)) {
      const buffered = this.bufferedAuthoritative.get(draft.conversationId);
      if (!buffered || this.shouldAdopt(buffered, draft))
        this.bufferedAuthoritative.set(draft.conversationId, draft);
      return;
    }
    if (!slot || isDirty(slot) || slot.held || !this.shouldAdopt(slot, draft)) return;
    if (!acknowledged && readAt === undefined && slot.id !== draft.id && this.displacedDraftIds.get(draft.conversationId)?.has(draft.id)) {
      void this.verifyDisplacedIdentity(slot, draft.conversationId);
      return;
    }
    const incomingContent = contentOf(draft);
    const changed = !sameDraftContent(slot.content, incomingContent);
    const structuralReplacement = slot.id !== draft.id || !sameStructure(slot.content, incomingContent);
    if (changed && structuralReplacement) {
      this.retainCopy(slot.key, slot.content);
      this.undoVersions.delete(slot.key);
    }
    this.takeOver(slot, draft.id);
    Object.assign(slot, {
      id: draft.id,
      conversationId: draft.conversationId,
      revision: draft.revision,
      content: incomingContent,
      error: undefined,
      acknowledgedContent: incomingContent,
    });
    if (acknowledged) slot.acknowledgedAt = ++this.acknowledgementCounter;
    if (changed) slot.recoveredCaptionSources.clear();
    if (changed && structuralReplacement) this.events.notice?.(slot.key, "remote-update");
    this.events.changed();
  }

  /**
   * Waits for queued saves. Unsaved or failed content blocks as a non-review failure; only a clean,
   * durably adopted host state reports review-required.
   */
  async flush(key: string): Promise<SaveOutcome> {
    // A reserved conversation's commands wait for the return that holds it. A waiter holds no reservation, so none can cycle.
    // The reservation is checked again after each queue wait: a return may reserve while an older command was settling.
    let slot: DraftSlot | undefined;
    do {
      await this.waitForReturns(this.resolve(key));
      slot = this.get(key);
      if (!slot) return { ok: true };
      await slot.queue;
    } while (this.returnGates.has(this.resolve(key)));
    if (this.reviewRequired.has(slot.key)) {
      if (isDirty(slot) || this.saveStates.get(slot.key) === "failed") return this.unsavedOutcome(slot);
      return this.reviewOutcome(slot);
    }
    return isDirty(slot) ? this.enqueue(slot) : { ok: true };
  }

  async beginComposeIntent(conversationId: string, recipientIds: string[]): Promise<SaveOutcome & { identity?: string }> {
    const existing = this.get(conversationId);
    const slot = this.ensure(conversationId);
    const identity = slot.identity;
    const flushed = await this.flush(conversationId);
    if (!flushed.ok) return flushed;
    const outcome = await this.runComposeIntent(slot, () => bridge.begin_compose_intent({ conversationId, recipientIds }), undefined, identity);
    if (!outcome.ok && !existing && !isDirty(slot) && !slot.id && this.slots.get(slot.key) === slot)
      this.slots.delete(slot.key);
    return outcome;
  }

  async endComposeIntent(key: string, returnToConversationId?: string, expectedIdentity?: string): Promise<SaveOutcome> {
    const slot = this.get(key);
    if (!slot || (expectedIdentity !== undefined && slot.identity !== expectedIdentity)) return { ok: true };
    const identity = slot.identity;
    const flushed = await this.flush(key);
    if (expectedIdentity !== undefined && (this.get(key) !== slot || slot.identity !== expectedIdentity)) return { ok: true };
    if (!flushed.ok) return flushed;
    const outcome = await this.runComposeIntent(slot, () => {
      if (!slot.id) return Promise.resolve(undefined);
      return bridge.end_compose_intent({
        id: slot.id, conversationId: slot.conversationId, expectedRevision: slot.revision, returnToConversationId,
      });
    }, returnToConversationId, identity);
    if (expectedIdentity !== undefined && (this.get(key) !== slot || slot.identity !== expectedIdentity)) return { ok: true };
    return outcome.ok ? { ok: true } : outcome;
  }

  /**
   * Runs an intent call on the source's own queue. A return reserves its origin only around its host call. Serialization is
   * public `flush(key)`: it awaits any reservation on the resolved key before it reads the slot, so begin, a flag-only end and
   * the send preflight all run after the return that holds the key, and then meet the ordinary checks. A return that finds its
   * origin busy, reserved, under review, or recovering is refused before the host is called, with a plain error. Invariant: a
   * return awaits nothing but its host call while it holds a reservation, and a waiter holds none while it waits, so no cycle.
   */
  private runComposeIntent(slot: DraftSlot, operation: () => Promise<Draft | undefined>, destination: string | undefined, requestedIdentity: string): Promise<SaveOutcome & { identity?: string }> {
    const session = this.sessionGeneration;
    const run = slot.queue.catch(() => undefined).then(async (): Promise<SaveOutcome & { identity?: string }> => {
      if (!this.isCurrent(slot, slot.key, session)) return { ok: false, error: DELETED_MESSAGE };
      if (slot.held) return { ok: false, error: SEND_MESSAGE };
      // A repeated return finds the draft already on its origin: the first call has made the move.
      if (destination && slot.conversationId === destination) return { ok: true };
      // Captured before the pre-operation save: that save may move the slot, and a moved source is not returned.
      // The identity the command was issued against: a flush that moved the draft leaves it, and the command is refused.
      const before = { identity: requestedIdentity, conversationId: slot.conversationId, generation: slot.generation };
      if (slot.identity !== before.identity) return { ok: false, error: DELETED_MESSAGE };
      if (isDirty(slot)) {
        const saved = await this.save(slot, session);
        if (!saved.ok) return saved;
      }
      if (!this.isCurrent(slot, slot.key, session)) return { ok: false, error: DELETED_MESSAGE };
      if (slot.identity !== before.identity || slot.conversationId !== before.conversationId)
        return { ok: false, error: "This draft moved before it could be returned. Review it, then close again." };
      if (isDirty(slot) || slot.generation !== before.generation) return this.unsavedOutcome(slot);
      // Nothing is awaited from here to the host call: the origin check, the reservation and the call are one step.
      // Only a return (a command with a return target) takes the return-specific landing and fold routing; begin and a flag-only end do not.
      const returning = destination !== undefined;
      const origin = destination ? this.resolve(destination) : undefined;
      if (origin) {
        const refusal = this.returnRefusal(slot, origin);
        if (refusal) return refusal;
      }
      const oldId = slot.id;
      const oldConversationId = slot.conversationId;
      const oldRevision = slot.revision;
      const release = this.reserveReturn(origin);
      if (returning) this.returningSlots.add(slot);
      try {
        const draft = await operation();
        if (!draft) return { ok: true };
        if (session !== this.sessionGeneration) return { ok: false, error: DELETED_MESSAGE };
        if (!this.isCurrent(slot, slot.key, session)) {
          const outcome = this.reconcileIntentReply(slot, draft, returning && slot.generation !== before.generation);
          return outcome.ok ? { ...outcome, identity: this.get(draft.conversationId)?.identity } : outcome;
        }
        // A host event that replaces the source supersedes the reply. A replaced origin does not: the reply lands on it (below).
        if (slot.identity !== before.identity) {
          return { ...this.reviewOutcome(slot), key: slot.key };
        }
        if (!destination && !this.acceptsIntentResponse(slot, draft)) {
          return { ...this.reviewOutcome(slot), key: slot.key };
        }
        // A send that owns the source, or the conversation the host moved it onto, keeps its slot until it settles.
        const reply = this.slots.get(draft.conversationId);
        if (this.ownsSend(slot) || (reply && reply !== slot && this.ownsSend(reply))) return this.holdForReview(slot);
        // The host has moved the draft off the old conversation, so the old identity is displaced before anything lands.
        if (oldId && oldConversationId !== draft.conversationId) this.retireDraftIdentity(oldId, oldConversationId, oldRevision);
        if (reply && reply !== slot) {
          const placement = this.landingOf(reply, draft);
          if (placement === "keep") return this.keepReturnedDraft(slot, reply);
          if (placement === "dirty") return this.returnIntoDirtyDestination(slot, draft);
        }
        if (draft.conversationId !== slot.conversationId && !this.rekey(slot, draft.conversationId))
          return this.returnIntoDirtyDestination(slot, draft);
        this.unconfirmedSuccessors.delete(slot);
        const changedDuringReturn = Boolean(origin && slot.generation !== before.generation);
        // The attachments the user has while the reply is landing; the landing below replaces the live list.
        const localAttachmentIds = slot.content.attachmentIds;
        if (changedDuringReturn) this.retainCopy(slot.key, slot.content);
        this.takeOver(slot, draft.id);
        Object.assign(slot, {
          id: draft.id, conversationId: draft.conversationId, revision: draft.revision,
          acknowledgedContent: contentOf(draft), acknowledgedAt: ++this.acknowledgementCounter,
          savedGeneration: before.generation, error: undefined,
        });
        if (slot.generation === before.generation || changedDuringReturn) slot.content = contentOf(draft);
        else slot.content = { ...slot.content, recipientIds: draft.recipientIds, gatewayId: draft.gatewayId, simId: draft.simId, groupName: draft.groupName };
        this.hydrated.add(draft.conversationId);
        const landedIdentity = slot.identity;
        this.events.changed();
        if (changedDuringReturn) {
          // The reply is the base; the attachments the user added during the return that it does not carry follow it. Those
          // are unsaved, so the slot stays dirty and the next write carries them against the returned draft.
          const extras = localAttachmentIds.filter(id => !draft.attachmentIds.includes(id));
          slot.content = { ...slot.content, attachmentIds: [...draft.attachmentIds, ...extras] };
          if (extras.length === 0) slot.savedGeneration = slot.generation;
          return this.reviewReply(slot);
        }
        return { ok: true, identity: landedIdentity };
      } catch (error) {
        return { ok: false, error: errorText(error), code: errorCode(error) };
      } finally {
        this.returningSlots.delete(slot);
        release();
      }
    });
    slot.queue = run.catch(() => undefined);
    return run;
  }

  /** The reasons a return is refused before the host is called: another return holds the origin or the source, or the origin is busy. */
  private returnRefusal(slot: DraftSlot, origin: string): SaveOutcome | undefined {
    if (this.returnGates.has(origin) || this.returnGates.has(slot.key)) return { ok: false, error: "Another return is in progress for this draft. Retry once it has finished." };
    const target = this.slots.get(origin);
    if (!target || target === slot) return undefined;
    if (target.held || this.pendingSentVerification.has(target.key) || this.unconfirmedSuccessors.has(target)) return { ok: false, error: SEND_MESSAGE };
    if (this.recoverySaves.has(target.key)) return { ok: false, error: "Draft recovery is in progress. Retry once it has finished." };
    if (this.reviewRequired.has(target.key)) return { ok: false, error: "This draft needs review before it can be returned. Review it, then close again." };
    if (isDirty(target) || target.saving || target.pendingSave) return { ok: false, error: "Draft has unsaved changes. Retry saving before closing." };
    return undefined;
  }

  /**
   * How a returned draft lands on the slot that already holds its conversation. Identity and revision are decided first: a
   * different draft, or the same draft at a newer revision than the reply, is "keep" (the slot's identity and base stay, and
   * the reply waits there for review). Otherwise a dirty slot is "dirty" (its live text and its base stay), and a clean one is
   * "install" (it takes the reply).
   */
  private landingOf(landing: DraftSlot, host: Draft): "install" | "dirty" | "keep" {
    if (landing.id && (landing.id !== host.id || !revisionAtLeast(host.revision, landing.revision))) return "keep";
    return isDirty(landing) ? "dirty" : "install";
  }

  /** Attachments of the source that a dirty slot does not hold join its live list, so no write loses them (see round 4 T2). */
  private addSourceAttachments(landing: DraftSlot, source: DraftContent) {
    if (isDirty(landing)) this.unionSourceAttachments(landing, source);
  }

  /**
   * Adds the source's attachments the landing does not hold, after the landing's own list. A change that is not yet in any
   * write marks the slot dirty by advancing its generation, so its next write carries the files.
   */
  private unionSourceAttachments(landing: DraftSlot, source: DraftContent) {
    const missing = source.attachmentIds.filter(id => !landing.content.attachmentIds.includes(id));
    if (missing.length === 0) return;
    landing.content = { ...landing.content, attachmentIds: [...landing.content.attachmentIds, ...missing] };
    landing.generation += 1;
  }

  /**
   * Lands a moved or returned source on a slot that keeps its own content. A clean slot takes the reply's identity and revision
   * only when it has no draft, or holds the same draft at an older revision; a dirty slot's base never changes (its ordinary
   * save meets the stale catch-up). A different draft keeps its identity, and a newer revision is never replaced by an older
   * one. Dirty content is kept and gains the source's attachments. The source's text is the retained copy.
   * The caller reports review.
   */
  private landReturnedDraft(landing: DraftSlot, host: Draft, source: DraftContent) {
    this.retainCopy(landing.key, { ...source });
    // A dirty slot's base is never changed by a landing: its ordinary save meets production's stale catch-up instead.
    const takesBase = !isDirty(landing) && (!landing.id || (landing.id === host.id && revisionAtLeast(host.revision, landing.revision) && host.revision !== landing.revision));
    if (takesBase) {
      this.takeOver(landing, host.id);
      Object.assign(landing, {
        id: host.id, conversationId: host.conversationId, revision: host.revision,
        acknowledgedContent: contentOf(host), acknowledgedAt: ++this.acknowledgementCounter, content: contentOf(host),
      });
    }
    this.addSourceAttachments(landing, source);
    this.hydrated.add(host.conversationId);
    this.events.changed();
  }

  /** The landing slot keeps its own draft; the source folds into it (a confirmed redirect) and the reply waits there for review. */
  private keepReturnedDraft(source: DraftSlot, landing: DraftSlot): SaveOutcome {
    this.retainCopy(landing.key, { ...source.content });
    this.addSourceAttachments(landing, source.content);
    const folds = this.slots.get(source.key) === source;
    this.followMerge(source.key, landing.key);
    if (folds && this.slots.get(source.key) !== source) this.events.rekeyed(source.key, landing.key);
    return this.reviewReply(landing);
  }

  /**
   * Whether an intent call's response may replace a slot that changed during the call. A host refresh can apply the
   * draft's new revision before the response arrives, and the response carries that same revision, so for the same draft
   * equal counts as adoptable; an older response does not. shouldAdopt stays strict for its other callers.
   */
  private acceptsIntentResponse(target: DraftSlot, draft: Draft): boolean {
    if (!target.id || draft.id !== target.id) return true;
    return revisionAtLeast(draft.revision, target.revision);
  }

  /**
   * The source was folded into its survivor while the return was pending (a confirmed redirect): the reply is reconciled on the
   * survivor with the same landing rules, and a send-owned survivor holds the reply for review without a base.
   */
  private reconcileIntentReply(slot: DraftSlot, host: Draft, changed: boolean): SaveOutcome {
    // Only a survivor reached through this slot's own alias is the reply's draft; a new slot that later took the key is not.
    const survivorKey = this.resolve(slot.key);
    const survivor = survivorKey === slot.key ? undefined : this.get(survivorKey);
    if (!survivor || survivor === slot || survivor.conversationId !== host.conversationId) return { ok: false, error: DELETED_MESSAGE };
    if (this.ownsSend(survivor)) {
      this.retainCopy(survivor.key, { ...slot.content });
      return this.holdForReview(survivor);
    }
    const landing = this.landingOf(survivor, host);
    // The source's content is frozen at the fold, so its live attachments are the ones the user attached during the call. They
    // join the survivor's list after the reply's list, and the union makes a clean survivor dirty, so its next write carries them.
    if (landing === "keep") {
      if (changed) this.unionSourceAttachments(survivor, slot.content);
      return this.keepReturnedDraft(slot, survivor);
    }
    this.landReturnedDraft(survivor, host, slot.content);
    if (changed) this.unionSourceAttachments(survivor, slot.content);
    if (landing === "install" && !changed) return { ok: true };
    return this.reviewReply(survivor);
  }

  /**
   * The host has moved a returned draft onto a conversation whose slot holds unsaved edits. The source folds into that slot
   * (followMerge), the slot keeps its live text and its base (a dirty slot's base never changes: see landReturnedDraft), and
   * one re-key is reported.
   * The host's merged body is not copied: it is the source text plus the destination's stored text, which the destination's
   * newer edit supersedes.
   */
  private returnIntoDirtyDestination(source: DraftSlot, host: Draft): SaveOutcome {
    const previousKey = source.key;
    const destination = this.slots.get(host.conversationId);
    // rekey refuses only a dirty destination slot, so one is present here.
    if (!destination) return { ...this.reviewOutcome(source), key: source.key };
    this.followMerge(previousKey, destination.key);
    // followMerge refuses a held or send-conflicted source and keeps it: nothing was folded, so nothing is re-keyed.
    if (this.slots.get(previousKey) === source) return this.reviewReply(source);
    this.landReturnedDraft(destination, host, source.content);
    this.events.rekeyed(previousKey, destination.key);
    return this.reviewReply(destination);
  }

  /** Flush live draft slots, optionally skipping held slots, and report the first failure keyed to its draft. */
  async flushAll(options?: { skipHeld?: boolean }): Promise<SaveOutcome> {
    let review: SaveOutcome | undefined;
    let failure: SaveOutcome | undefined;
    for (const slot of [...this.slots.values()]) {
      if (options?.skipHeld && slot.held) continue;
      const outcome = await this.flush(slot.key);
      if (outcome.ok) continue;
      const attributed: SaveOutcome = { ...outcome, key: slot.key };
      if (outcome.reviewRequired) review ??= attributed;
      else failure ??= attributed;
    }
    return failure ?? review ?? { ok: true };
  }

  /**
   * Follows a host merge that redirected `from` to the survivor `to`. `from` then resolves to `to`, so
   * the composer identity and the window keep their place. Without a survivor slot the source slot
   * moves. With one, the survivor keeps its own content: unsaved source text becomes a retained copy
   * there for review, and a clean source is dropped. A held source is left alone because its send
   * settles against that slot.
   * Returns true when the survivor now holds the source's draft (the source slot moved, or was already the survivor's);
   * false when the survivor keeps its own draft, or the source did not move.
   */
  followMerge(from: string, to: string): boolean {
    return this.mergeSource(from, to, true);
  }

  /**
   * The body of followMerge. `from` aliases to `to` only when the host confirmed the redirect (`confirmed`) or `from` is a
   * local key. A move's own review folds without a confirmed redirect: the established source keeps its key.
   */
  private mergeSource(from: string, to: string, confirmed: boolean): boolean {
    if (from === to || this.resolve(to) === from) return false;
    const source = this.get(from);
    if (source?.held) return false;
    const destination = this.slots.get(to);
    if (source && destination && isDirty(source) && (this.unconfirmedSuccessors.has(source) || source.error?.code === "send-clear-conflict")) {
      this.reviewRequired.add(source.key);
      this.failSave(source, "Draft moved while the send was unconfirmed. Your new content is kept here for review.", "send-clear-conflict");
      return false;
    }
    if (confirmed || isLocalDraftKey(from)) this.aliases.set(from, to);
    if (!source) {
      this.events.changed();
      return false;
    }
    if (source.key === to) {
      this.events.changed();
      return true;
    }
    if (!destination) {
      this.moveSlot(source, to);
      this.events.changed();
      return true;
    }
    const copy = source.content;
    const copyDiffers = isDirty(source) && Boolean(copy.text || copy.attachmentIds.length) && !sameDraftContent(destination.content, copy);
    this.migrateRetained(source.key, to);
    this.slots.delete(source.key);
    // A queued save of a source folded during its return completes with the survivor's write (settleFolded), not an early success.
    if (this.returningSlots.has(source)) this.foldedInto.set(source, destination);
    this.saveStates.delete(source.key);
    if (copyDiffers) {
      this.retainCopy(to, copy);
      this.reviewRequired.add(to);
      this.events.notice?.(to, "moved");
    }
    this.events.changed();
    return false;
  }

  hold(key: string) {
    const slot = this.get(key);
    if (slot) slot.held = true;
  }

  clearForSend(key: string) {
    const slot = this.get(key);
    if (!slot) return;
    this.unconfirmedSuccessors.delete(slot);
    slot.content = { ...slot.content, text: "", attachmentIds: [], groupName: undefined };
    this.events.changed();
  }

  restoreForSend(key: string, content: DraftContent): void {
    const slot = this.get(key);
    if (!slot) return;
    const cleared = { ...content, text: "", attachmentIds: [], groupName: undefined };
    if (sameDraftContent(slot.content, cleared)) {
      slot.content = content;
      slot.savedGeneration = slot.generation;
    } else {
      const next = slot.content;
      slot.content = {
        ...next,
        text: next.text === content.text || next.text.startsWith(`${content.text}\n`)
          ? next.text
          : [content.text, next.text].filter(Boolean).join("\n"),
        attachmentIds: [...new Set([...content.attachmentIds, ...next.attachmentIds])],
        groupName: next.groupName ?? content.groupName,
      };
    }
    this.events.changed();
  }

  preserveUnconfirmedSend(key: string, content: DraftContent, submittedRevision?: string): void {
    const slot = this.get(key);
    if (!slot) return;
    const cleared = { ...content, text: "", attachmentIds: [], groupName: undefined };
    if (sameDraftContent(slot.content, cleared)) {
      slot.content = content;
      slot.savedGeneration = slot.generation;
    } else {
      this.retainCopy(slot.key, content);
      if (submittedRevision && /^[1-9]\d*$/.test(submittedRevision) && /^\d+$/.test(slot.revision) && BigInt(submittedRevision) >= BigInt(slot.revision))
        slot.revision = submittedRevision;
      this.unconfirmedSuccessors.set(slot, { id: slot.id, revision: slot.revision });
    }
    this.events.changed();
  }

  release(key: string) {
    const slot = this.get(key);
    if (!slot) return;
    slot.held = false;
    if (isDirty(slot)) void this.enqueue(slot);
  }

  /** A discarded draft is removed only after its serialized saves have completed. */
  remove(key: string) {
    const resolved = this.resolve(key);
    const slot = this.slots.get(resolved);
    if (slot?.id) this.retireIdentity(slot);
    this.tombstones.add(resolved);
    this.slots.delete(resolved);
    this.events.changed();
  }

  adoptRevision(key: string, revision: string): void {
    if (!/^\d+$/.test(revision)) return;
    const slot = this.get(key);
    if (!slot) return;
    if (/^\d+$/.test(slot.revision) && BigInt(revision) < BigInt(slot.revision)) return;
    slot.revision = revision;
  }

  /** The host cleared the sent draft; edits typed during the send stay as fresh content on the same draft id. */
  markSent(key: string, sentGeneration: number, revision?: string, postSendContent?: Partial<DraftContent>, clearRecipients = false) {
    const slot = this.get(key);
    if (!slot) return;
    slot.recoveredCaptionSources.clear();
    const cleared: DraftContent = {
      ...slot.content,
      text: "",
      attachmentIds: [],
      ...(clearRecipients ? { recipientIds: [] } : {}),
    };
    const mergedPostSend = postSendContent
      ? { ...cleared, ...postSendContent, ...(clearRecipients ? { recipientIds: [] } : {}) }
      : undefined;
    if (!revision) {
      slot.held = true;
      slot.content = mergedPostSend ?? cleared;
      if (postSendContent && slot.generation <= sentGeneration) slot.generation = sentGeneration + 1;
      slot.acknowledgedContent = cleared;
      slot.savedGeneration = sentGeneration;
      this.pendingSentVerification.set(slot.key, sentGeneration);
      void this.verifySentRevision(slot, sentGeneration);
      this.events.changed();
      return;
    }
    Object.assign(slot, {
      revision,
      held: false,
      error: undefined,
    });
    slot.acknowledgedAt = ++this.acknowledgementCounter;
    slot.acknowledgedContent = cleared;
    if (slot.generation > sentGeneration) {
      if (mergedPostSend) slot.content = mergedPostSend;
      else if (clearRecipients) slot.content = { ...slot.content, recipientIds: [] };
      void this.enqueue(slot);
    } else {
      slot.content = cleared;
      slot.savedGeneration = slot.generation;
      slot.acknowledgedContent = slot.content;
    }
    this.events.changed();
  }

  private async verifySentRevision(slot: DraftSlot, sentGeneration: number): Promise<SaveOutcome> {
    const session = this.sessionGeneration;
    const key = slot.key;
    let current: Draft | undefined;
    try {
      current = await this.loadDraft(slot.conversationId);
    } catch (error) {
      if (!this.isCurrent(slot, key, session)) return { ok: true };
      slot.held = false;
      this.failSave(slot, errorText(error), errorCode(error));
      return { ok: false, error: errorText(error) };
    }
    if (!this.isCurrent(slot, key, session)) return { ok: true };
    if (!current) {
      this.pendingSentVerification.delete(slot.key);
      slot.held = false;
      this.retainCopy(slot.key, slot.content);
      this.reviewRequired.add(slot.key);
      return this.failSave(slot, "Sent draft could not be verified before saving new edits.", "not-found");
    }
    if (current.id !== slot.id) {
      this.pendingSentVerification.delete(slot.key);
      slot.held = false;
      this.retainCopy(slot.key, slot.content);
      this.undoVersions.delete(slot.key);
      this.adoptHost(slot, current, "remote-update");
      this.events.changed();
      return this.reviewOutcome(slot);
    }
    const hostContent = contentOf(current);
    const acknowledgedBeforeSendVerification = slot.acknowledgedContent;
    const hasPostSendEdits = slot.generation > sentGeneration;
    this.pendingSentVerification.delete(slot.key);
    slot.revision = current.revision;
    slot.acknowledgedAt = ++this.acknowledgementCounter;
    slot.held = false;
    slot.error = undefined;
    this.saveStates.set(slot.key, "idle");
    slot.acknowledgedContent = hostContent;
    if (!hasPostSendEdits) {
      slot.content = hostContent;
      slot.savedGeneration = slot.generation;
    } else if (!sameDraftContent(hostContent, acknowledgedBeforeSendVerification)) {
      this.retainCopy(slot.key, hostContent);
    }
    if (isDirty(slot)) return this.enqueue(slot);
    this.events.changed();
    return { ok: true };
  }

  private ensure(key: string): DraftSlot {
    const resolved = this.resolve(key);
    let slot = this.slots.get(resolved);
    if (!slot) {
      slot = {
        key: resolved,
        id: "",
        conversationId: isLocalDraftKey(resolved) ? "" : resolved,
        revision: "0",
        content: blankContent(),
        generation: 0,
        savedGeneration: 0,
        held: false,
        queue: Promise.resolve(),
        acknowledgedContent: blankContent(),
        acknowledgedAt: 0,
        recoveredCaptionSources: new Set(),
        identity: this.nextIdentity(),
      };
      this.slots.set(resolved, slot);
    }
    return slot;
  }

  private enqueue(slot: DraftSlot): Promise<SaveOutcome> {
    const session = this.sessionGeneration;
    if (slot.pendingSave) return slot.pendingSave;
    if (slot.saving) {
      let pendingSave!: Promise<SaveOutcome>;
      const run = this.afterQueue(slot).then(() => {
        if (slot.pendingSave === pendingSave) slot.pendingSave = undefined;
        return this.runSave(slot, session);
      });
      pendingSave = run;
      slot.pendingSave = pendingSave;
      slot.queue = run.catch(() => undefined);
      return pendingSave;
    }
    slot.saving = true;
    const run = this.afterQueue(slot).then(() => this.runSave(slot, session));
    slot.queue = run.catch(() => undefined);
    return run;
  }

  private async runSave(slot: DraftSlot, session: number): Promise<SaveOutcome> {
    slot.saving = true;
    try {
      return await this.save(slot, session);
    } finally {
      slot.saving = false;
    }
  }

  private async save(slot: DraftSlot, session = this.sessionGeneration): Promise<SaveOutcome> {
    const key = slot.key;
    if (!this.isCurrent(slot, key, session)) return this.settleFolded(slot, session);
    if (this.isUnavailable(slot))
      return { ok: false, error: "This draft was deleted or moved elsewhere." };
    if (slot.error?.code === "send-clear-conflict") return this.unsavedOutcome(slot);
    if (slot.held)
      return {
        ok: false,
        error:
          "A send is in progress; your edits are kept and saved afterwards.",
      };
    if (this.pendingSentVerification.has(slot.key))
      return {
        ok: false,
        error: "Sent draft must be verified before saving new edits.",
      };
    if (!isLocalDraftKey(slot.key) && !this.hydrated.has(slot.conversationId))
      return { ok: false, error: "Draft is still loading. Retry once it is available." };
    if (!isDirty(slot))
      return slot.error
        ? { ok: false, error: slot.error.message }
        : { ok: true };
    this.saveStates.set(slot.key, "saving");
    // The edit count of the attempt that succeeds: a stale retry may submit edits the first attempt did not.
    let generation = slot.generation;
    let saved: Draft | undefined;
    let submittedContent: DraftContent | undefined;
    let acknowledgedBeforeSubmit: DraftContent | undefined;
    let contributingBeforeSubmit = new Set<string>();
    let submittedInput: DraftInput | undefined;
    for (let attempts = 0; attempts < 3; attempts += 1) {
      const input: DraftInput = {
        id: slot.id,
        conversationId: slot.conversationId,
        ...slot.content,
        expectedRevision: slot.revision,
      };
      submittedInput = input;
      generation = slot.generation;
      submittedContent = { ...slot.content };
      acknowledgedBeforeSubmit = { ...slot.acknowledgedContent };
      contributingBeforeSubmit = this.contributingKeys(slot);
      try {
        saved = await this.persist(input);
        if (!this.isCurrent(slot, key, session)) return this.settleReplyOnSurvivor(slot, key, session, saved);
        break;
      } catch (error) {
        if (!this.isCurrent(slot, key, session)) return { ok: true };
        if (this.isUnavailable(slot) || slot.held)
          return this.failSave(slot, "This draft changed while saving. Retry after it is available.");
        const code = errorCode(error);
        const successor = this.unconfirmedSuccessors.get(slot);
        if ((code === "stale-draft" || code === "draft-moved") && successor?.id === input.id
          && (successor.revision === input.expectedRevision || successor.clearRevision === input.expectedRevision)) {
          this.reviewRequired.add(slot.key);
          return this.failSave(slot, "Draft changed while the send was unconfirmed. Your new content is kept here for review.", "send-clear-conflict");
        }
        if (code === "draft-cleared-by-send" && successor?.id === input.id && successor.revision === input.expectedRevision) {
          const revision = errorDetail(error, "currentRevision");
          if (revision && /^\d+$/.test(revision) && /^\d+$/.test(input.expectedRevision) && BigInt(revision) > BigInt(input.expectedRevision)) {
            slot.revision = revision;
            slot.acknowledgedContent = { ...slot.acknowledgedContent, text: "", attachmentIds: [], groupName: undefined };
            this.unconfirmedSuccessors.set(slot, { ...successor, clearRevision: revision });
            continue;
          }
        }
        if (code === "stale-draft") {
          this.unconfirmedSuccessors.delete(slot);
          const caughtUp = await this.catchUpStaleSave(slot, session);
          if (session !== this.sessionGeneration) return { ok: true };
          if (caughtUp) continue;
          return slot.error ? { ok: false, error: slot.error.message } : this.reviewOutcome(slot);
        }
        if (code === "draft-moved" || code === "not-found") {
          const adopted = await this.adoptMovedOrMissing(slot, error, session);
          if (session !== this.sessionGeneration) return { ok: true };
          return adopted ? this.reviewOutcome(slot) : this.failSave(slot, errorText(error), code);
        }
        return this.failSave(slot, errorText(error), code);
      }
    }
    if (!saved) return this.failSave(slot, "Draft save could not be reconciled after 3 attempts.", "stale-draft");
    // The slot took another identity or revision while this save was in flight (a return installed it). The reply is for a
    // superseded body, so it must not reinstall its id, revision or content; the slot keeps what replaced it, for review.
    if (submittedInput && (submittedInput.id !== slot.id || submittedInput.expectedRevision !== slot.revision)) {
      this.saveStates.set(slot.key, "idle");
      this.events.changed();
      return { ...this.reviewOutcome(slot), key: slot.key };
    }
    if (this.isUnavailable(slot)) return { ok: false, error: "This draft was deleted or moved elsewhere." };
    if (saved.conversationId && saved.conversationId !== slot.conversationId) {
      if (!slot.id && !slot.conversationId) {
        if (submittedContent && sameAuthoredContent(contentOf(saved), submittedContent) && this.rekey(slot, saved.conversationId)) {
          this.hydrated.add(saved.conversationId);
        } else {
          this.retainCopy(slot.key, slot.content);
          this.adoptHost(slot, saved, "moved");
          return this.reviewOutcome(slot);
        }
      } else {
        // A sending source keeps its key, identity and send bookkeeping: the reply is kept for review, never re-keyed.
        if (this.ownsSend(slot)) return this.holdForReview(slot);
        this.adoptBufferedDestination(saved.conversationId);
        const destination = this.slots.get(saved.conversationId);
        if (destination && destination !== slot && this.destinationOrder(destination, saved) === "review")
          return this.reviewMovedSource(slot, destination);
        // Only the narrow own move is quiet; every other moved reply takes the review path below, unchanged from HEAD.
        const quiet = submittedContent && acknowledgedBeforeSubmit
          ? this.quietOwnMove(slot, saved, { generation, submitted: submittedContent, acknowledged: acknowledgedBeforeSubmit, contributing: contributingBeforeSubmit })
          : undefined;
        if (quiet) return quiet;
        this.retainCopy(slot.key, slot.content);
        this.undoVersions.delete(slot.key);
        this.adoptHost(slot, saved, "moved");
        return this.reviewOutcome(slot);
      }
    }
    this.unconfirmedSuccessors.delete(slot);
    this.hydrated.add(saved.conversationId || slot.conversationId);
    if (slot.id && slot.id !== saved.id) this.retireIdentity(slot);
    Object.assign(slot, {
      id: saved.id,
      revision: saved.revision,
      savedGeneration: Math.max(slot.savedGeneration, generation),
      error: undefined,
      acknowledgedContent: contentOf(saved),
      acknowledgedAt: ++this.acknowledgementCounter,
    });
    this.fenceUndoAfterSave(slot, generation, saved);
    if (slot.held) {
      this.saveStates.set(slot.key, "idle");
      return { ok: false, error: "A send is in progress; your edits are kept and saved afterwards." };
    }
    if (slot.generation === generation) slot.content = contentOf(saved);
    this.events.changed();
    this.saveStates.set(slot.key, "idle");
    this.events.notice?.(slot.key, "saved");
    return { ok: true };
  }

  /** A slot whose state a moved reply must not overwrite: unsaved edits, a held send, a sent verification, review, or conflict. */
  private isBusy(slot: DraftSlot, isSource = false): boolean {
    // A source is always dirty while its own save is in flight; only a destination must be clean.
    return (!isSource && isDirty(slot)) || slot.held || this.pendingSentVerification.has(slot.key) || this.reviewRequired.has(slot.key)
      || this.unconfirmedSuccessors.has(slot) || slot.error?.code === "send-clear-conflict";
  }

  /**
   * The quiet own move, the only moved reply save answers without review. It applies only when ALL hold:
   * - this window changed the recipients to a non-empty canonical set (order, formatting and duplicates ignored), and the
   *   reply returns exactly that set;
   * - the reply repeats the submitted text and attachments exactly (no merge with a draft already at the destination);
   * - neither the source nor an existing destination is busy (see isBusy);
   * - the destination was absent or blank when the request was submitted, so nothing there could have been merged in;
   * - the destination is now absent, blank, or already holds the reply's draft at a revision the reply does not pass;
   * - the reply's route pair (gatewayId, simId) equals the submitted one: a route the host supplied is not the user's choice.
   * Otherwise it returns undefined without changing anything, and save takes the moved-reply review path (see adoptHost).
   */
  private quietOwnMove(slot: DraftSlot, saved: Draft, attempt: SubmittedMove): SaveOutcome | undefined {
    const { generation, submitted, acknowledged, contributing } = attempt;
    const requested = recipientSetKey(submitted.recipientIds);
    if (!requested || requested === recipientSetKey(acknowledged.recipientIds)) return undefined;
    if (recipientSetKey(saved.recipientIds) !== requested) return undefined;
    if (saved.text !== submitted.text || !sameAttachments(contentOf(saved), submitted)) return undefined;
    // A route the submission did not carry was supplied by the host (an unseen destination's stored route): not a pure move.
    if (saved.gatewayId !== submitted.gatewayId || saved.simId !== submitted.simId) return undefined;
    if (this.isBusy(slot, true)) return undefined;
    if (contributing.has(saved.conversationId)) return undefined;
    const destination = this.slots.get(saved.conversationId);
    if (destination && destination !== slot) {
      if (this.isBusy(destination)) return undefined;
      if (destination.id && destination.id !== saved.id) return undefined;
      if (destination.id === saved.id && revisionAtLeast(destination.revision, saved.revision)) return this.foldOwnMove(slot, destination, saved, generation);
    }
    // The old identity is displaced under the source conversation, before the slot leaves it.
    if (slot.id && slot.id !== saved.id) this.retireDraftIdentity(slot.id, slot.conversationId, slot.revision);
    this.takeOver(slot, saved.id);
    this.undoVersions.delete(slot.key);
    this.saveStates.delete(slot.key);
    this.rekey(slot, saved.conversationId);
    // A local edit made during the save is kept whole (recipients, route and group name included); the slot stays dirty.
    if (slot.generation === generation) slot.content = contentOf(saved);
    Object.assign(slot, {
      id: saved.id,
      conversationId: saved.conversationId,
      revision: saved.revision,
      error: undefined,
      acknowledgedContent: contentOf(saved),
      acknowledgedAt: ++this.acknowledgementCounter,
      savedGeneration: generation,
    });
    this.hydrated.add(saved.conversationId);
    this.saveStates.set(slot.key, "idle");
    this.events.changed();
    this.events.notice?.(slot.key, "saved");
    return { ok: true };
  }

  /**
   * The reply's draft is already at the destination at a revision it does not pass (a refresh won the race). The destination
   * keeps its content; the source folds into it. A local edit made during the save moves onto the destination, which then
   * saves to its own id and revision.
   */
  private foldOwnMove(slot: DraftSlot, destination: DraftSlot, saved: Draft, generation: number): SaveOutcome {
    if (slot.id && slot.id !== saved.id) this.retireDraftIdentity(slot.id, slot.conversationId, slot.revision);
    const from = slot.key;
    const localEdits = slot.generation !== generation;
    // The source's queued saves still complete with the destination's write; only a local key may alias (see mergeSource).
    this.foldedInto.set(slot, destination);
    if (localEdits) {
      destination.content = { ...slot.content };
      destination.generation += 1;
    }
    this.migrateRetained(from, destination.key);
    if (isLocalDraftKey(from)) this.aliases.set(from, destination.key);
    this.slots.delete(from);
    this.saveStates.delete(from);
    this.events.rekeyed(from, destination.key);
    this.events.changed();
    if (localEdits) void this.enqueue(destination);
    return { ok: true };
  }

  /**
   * A save still queued on a slot that a move folded: while the destination it was folded into is current, it completes with the
   * destination's own write. Otherwise it reports success, because the draft it was for is settled elsewhere.
   */
  private settleFolded(slot: DraftSlot, session: number): Promise<SaveOutcome> {
    const destination = this.foldedInto.get(slot);
    if (destination && this.isCurrent(destination, destination.key, session)) return this.enqueue(destination);
    return Promise.resolve({ ok: true });
  }

  /**
   * The point at which a queued write to a slot may start: after the slot's earlier work and after any return reserving its
   * key (ordinary writes: edit, retry, release, saveAsNew). Commands reach a reservation through `flush` (see runComposeIntent).
   */
  private afterQueue(slot: DraftSlot): Promise<void> {
    return slot.queue.catch(() => undefined).then(() => this.waitForReturns(slot.key));
  }

  private async waitForReturns(key: string): Promise<void> {
    for (let gate = this.returnGates.get(key); gate; gate = this.returnGates.get(key)) await gate.settled;
  }

  /** Reserves a return's destination exclusively until its host call and adoption settle; the returned function releases it. */
  private reserveReturn(destination: string | undefined): () => void {
    if (!destination) return () => undefined;
    let release!: () => void;
    const gate = { settled: new Promise<void>(resolve => { release = resolve; }), release: () => release() };
    this.returnGates.set(destination, gate);
    return () => {
      gate.release();
      if (this.returnGates.get(destination) === gate) this.returnGates.delete(destination);
    };
  }

  /** A slot whose send, or the verification of one, has not settled: its key and identity must not change meanwhile. */
  private ownsSend(slot: DraftSlot): boolean {
    return slot.held || this.pendingSentVerification.has(slot.key) || this.unconfirmedSuccessors.has(slot);
  }

  /**
   * A host draft arrived for a slot that a send owns, or for a conversation whose send owns it. Nothing is re-keyed or
   * overwritten: the slot keeps its identity and its local text is kept as a retained copy for review. The host draft is not copied.
   */
  private holdForReview(slot: DraftSlot): SaveOutcome {
    this.retainCopy(slot.key, slot.content);
    this.undoVersions.delete(slot.key);
    return this.reviewReply(slot);
  }

  /**
   * Review for a move or return: the slot keeps its live text and its ordinary save path, no host copy is added (see
   * returnIntoDirtyDestination), and `reviewRequired` with one `moved` notice tells the user. flush reports review until the
   * review is acknowledged or the slot is edited.
   */
  private reviewReply(slot: DraftSlot): SaveOutcome {
    this.reviewRequired.add(slot.key);
    this.saveStates.set(slot.key, "idle");
    this.events.notice?.(slot.key, "moved");
    this.events.changed();
    return { ok: false, error: REVIEW_MESSAGE, reviewRequired: true, key: slot.key };
  }

  /** A moved reply whose destination is newer, or another draft: the source folds into the destination, and the reply waits there. */
  private reviewMovedSource(source: DraftSlot, destination: DraftSlot): SaveOutcome {
    this.undoVersions.delete(source.key);
    // The destination keeps its newer base; only the source's attachments it lacks join its live list.
    this.addSourceAttachments(destination, source.content);
    this.foldedInto.set(source, destination);
    this.mergeSource(source.key, destination.key, false);
    return this.reviewReply(destination);
  }

  /**
   * How a move's destination relates to the reply. "equivalent": the exact reply already applied there. "review": another
   * draft holds the destination, or the same draft is strictly newer there than the reply. "replace": no draft, an older
   * one, or the reply's own revision with other content (the host's answer for that revision, adopted with review).
   */
  private destinationOrder(destination: DraftSlot, saved: Draft): "equivalent" | "replace" | "review" {
    if (!destination.id) return "replace";
    if (destination.id !== saved.id) return "review";
    if (destination.revision === saved.revision) return sameDraftContent(destination.acknowledgedContent, contentOf(saved)) ? "equivalent" : "replace";
    return revisionAtLeast(destination.revision, saved.revision) ? "review" : "replace";
  }

  /** A destination event buffered before its first hydration is applied before a move reply is judged against that conversation. */
  private adoptBufferedDestination(conversationId: string) {
    const buffered = this.bufferedAuthoritative.get(conversationId);
    if (buffered && !this.hydrated.has(conversationId)) this.adopt(conversationId, buffered);
  }

  /** The source was folded or dropped while its save was in flight: the reply is judged on the survivor, not reported as success. */
  private settleReplyOnSurvivor(slot: DraftSlot, key: string, session: number, saved: Draft): SaveOutcome {
    if (session !== this.sessionGeneration) return { ok: true };
    const survivorKey = this.resolve(key);
    const survivor = survivorKey === key ? undefined : this.get(survivorKey);
    if (!survivor || survivor === slot || survivor.conversationId !== saved.conversationId) return { ok: true };
    return this.destinationOrder(survivor, saved) === "equivalent" ? { ok: true } : this.reviewReply(survivor);
  }

  /** Keys of the other slots that hold a stored draft, content or an unsaved edit: destinations a move could merge into. */
  private contributingKeys(slot: DraftSlot): Set<string> {
    const keys = new Set<string>();
    for (const [key, other] of this.slots) {
      if (other !== slot && (other.id || other.content.text || other.content.attachmentIds.length || isDirty(other))) keys.add(key);
    }
    return keys;
  }

  private async saveAsNewRecovery(slot: DraftSlot, session: number): Promise<SaveOutcome> {
    const key = slot.key;
    if (!this.isCurrent(slot, key, session)) return { ok: true };
    if (slot.error?.code !== "not-found") return { ok: true };
    if (slot.held) return { ok: false, error: "A send is in progress; your edits are kept and saved afterwards." };
    const generation = slot.generation;
    const submittedContent = { ...slot.content };
    this.saveStates.set(key, "saving");
    this.events.changed();
    let saved: Draft;
    try {
      saved = await this.persist({
        id: "",
        conversationId: slot.conversationId,
        ...submittedContent,
        expectedRevision: "0",
      });
    } catch (error) {
      if (!this.isCurrent(slot, key, session)) return { ok: true };
      if (errorCode(error) !== "not-found") return this.failSave(slot, errorText(error), "not-found");
      try {
        saved = await this.persist({
          id: "",
          conversationId: "",
          ...submittedContent,
          expectedRevision: "0",
        });
      } catch (fallbackError) {
        if (!this.isCurrent(slot, key, session)) return { ok: true };
        return this.failSave(slot, errorText(fallbackError), "not-found");
      }
    }
    if (!this.isCurrent(slot, key, session)) return { ok: true };
    const recoveryKey = slot.key;
    const oldConversationId = slot.conversationId;
    if (saved.conversationId !== slot.conversationId && !this.rekey(slot, saved.conversationId))
      return this.failSave(slot, "New draft could not be opened safely. Your text is kept.", "not-found");
    if (recoveryKey !== slot.key) this.aliases.set(recoveryKey, slot.key);

    if (slot.id && slot.id !== saved.id) this.retireDraftIdentity(slot.id, oldConversationId, slot.revision);
    Object.assign(slot, {
      id: saved.id,
      revision: saved.revision,
      savedGeneration: Math.max(slot.savedGeneration, generation),
      error: undefined,
      acknowledgedContent: contentOf(saved),
      acknowledgedAt: ++this.acknowledgementCounter,
    });
    this.reviewRequired.delete(slot.key);
    this.hydrated.add(saved.conversationId);
    this.saveStates.set(slot.key, "idle");
    if (slot.generation === generation) slot.content = contentOf(saved);
    this.events.changed();
    this.events.notice?.(slot.key, "saved");
    if (isDirty(slot)) void this.enqueue(slot);
    return { ok: true };
  }

  /** Reconciles a rejected CAS write without replacing recipient, attachment, or route changes. */
  private async catchUpStaleSave(slot: DraftSlot, session = this.sessionGeneration): Promise<boolean> {
    const key = slot.key;
    let current: Draft | undefined;
    try {
      current = await this.loadDraft(slot.conversationId);
    } catch (error) {
      if (!this.isCurrent(slot, key, session)) return false;
      this.failSave(slot, errorText(error), errorCode(error));
      return false;
    }
    if (!this.isCurrent(slot, key, session)) return false;
    if (!current) {
      this.failSave(slot, "Draft no longer exists.", "not-found");
      return false;
    }
    if (current.id !== slot.id && slot.id) {
      this.retainCopy(slot.key, slot.content);
      this.undoVersions.delete(slot.key);
      this.adoptHost(slot, current, current.conversationId === slot.conversationId ? "remote-update" : "moved");
      return false;
    }
    const hostContent = contentOf(current);
    if (!sameStructure(slot.acknowledgedContent, hostContent)) {
      this.retainCopy(slot.key, slot.content);
      this.undoVersions.delete(slot.key);
      this.adoptHost(slot, current, "remote-update");
      return false;
    }
    if (!sameDraftContent(slot.acknowledgedContent, hostContent)) {
      this.preserveUndo(slot, hostContent, current);
      this.events.notice?.(slot.key, "replaced");
    }
    this.installIdentity(slot, current);
    slot.acknowledgedAt = ++this.acknowledgementCounter;
    slot.acknowledgedContent = hostContent;
    return true;
  }

  private async adoptMovedOrMissing(slot: DraftSlot, error: unknown, session = this.sessionGeneration): Promise<boolean> {
    const destination = errorDetail(error, "conversationId");
    if (!destination) return false;
    let host: Draft | undefined;
    try {
      host = await this.loadDraft(destination);
    } catch {
      return false;
    }
    if (!this.isCurrent(slot, slot.key, session)) return false;
    if (!host) return false;
    this.retainCopy(slot.key, slot.content);
    this.undoVersions.delete(slot.key);
    this.adoptHost(slot, host, "moved");
    return true;
  }

  private adoptHost(slot: DraftSlot, host: Draft, event: "moved" | "remote-update"): boolean {
    const previousKey = slot.key;
    if (host.conversationId !== slot.conversationId && !this.rekey(slot, host.conversationId)) {
      const destination = this.slots.get(host.conversationId);
      if (destination) {
        // The destination keeps its live text. A dirty destination keeps its base: its ordinary save meets the stale catch-up,
        // which decides any conflict. A send that owns the destination keeps everything but the copy.
        if (this.ownsSend(destination)) this.retainCopy(destination.key, slot.content);
        else this.landReturnedDraft(destination, host, slot.content);
        this.reviewRequired.add(destination.key);
        this.events.notice?.(destination.key, "moved");
      }
      this.reviewRequired.add(host.conversationId);
      return false;
    }
    this.takeOver(slot, host.id);
    Object.assign(slot, {
      id: host.id,
      conversationId: host.conversationId,
      revision: host.revision,
      content: contentOf(host),
      acknowledgedContent: contentOf(host),
      acknowledgedAt: ++this.acknowledgementCounter,
      savedGeneration: slot.generation,
      error: undefined,
    });
    slot.recoveredCaptionSources.clear();
    this.saveStates.set(slot.key, "idle");
    this.reviewRequired.add(slot.key);
    this.events.notice?.(slot.key, event);
    if (previousKey !== slot.key) this.events.changed();
    return true;
  }

  private preserveUndo(slot: DraftSlot, content: DraftContent, reviewed: Draft) {
    if (!content.text && !content.attachmentIds.length) return;
    this.undoVersions.set(slot.key, {
      content: { ...content },
      generation: slot.generation,
      reviewedId: reviewed.id,
      reviewedRevision: reviewed.revision,
      reviewedContent: contentOf(reviewed),
    });
  }

  private fenceUndoAfterSave(slot: DraftSlot, generation: number, saved: Draft) {
    const undo = this.undoVersions.get(slot.key);
    if (!undo || undo.generation !== generation || slot.generation !== generation) return;
    undo.reviewedId = saved.id;
    undo.reviewedRevision = saved.revision;
    undo.reviewedContent = contentOf(saved);
  }

  private retainCopy(key: string, content: DraftContent) {
    if (!content.text && !content.attachmentIds.length) return;
    const retained = this.retainedVersions.get(key) ?? [];
    if (retained.some(version => sameDraftContent(version, content))) return;
    retained.push({ ...content });
    this.retainedVersions.set(key, retained);
  }

  /** Unsaved content under a pending review blocks close as a plain failure; it is never auto-saved over review. */
  private unsavedOutcome(slot: DraftSlot): SaveOutcome {
    slot.error ??= { message: "Draft has unsaved changes. Retry saving before closing." };
    if (this.saveStates.get(slot.key) !== "failed") {
      this.saveStates.set(slot.key, "failed");
      this.events.changed();
    }
    return { ok: false, error: slot.error.message };
  }

  /** Always a review failure: marks the slot for review and returns the review outcome. */
  private reviewOutcome(slot: DraftSlot): ReviewOutcome {
    this.reviewRequired.add(slot.key);
    this.saveStates.set(slot.key, "idle");
    return { ok: false, error: REVIEW_MESSAGE, reviewRequired: true };
  }

  private failSave(slot: DraftSlot, message: string, code?: string): SaveOutcome {
    slot.error = { message, code };
    this.saveStates.set(slot.key, "failed");
    this.events.notice?.(slot.key, "save-failed");
    this.events.changed();
    return { ok: false, error: message };
  }

  private async verifyBufferedIdentity(conversationId: string, snapshot: Draft | undefined) {
    const session = this.sessionGeneration;
    const slot = this.get(conversationId);
    const key = slot?.key;
    const readAt = this.mark();
    try {
      const current = await this.loadDraft(conversationId);
      if (!slot || !key || !this.isCurrent(slot, key, session) || (snapshot && slot.id !== snapshot.id) || isDirty(slot) || slot.held || this.isObsoleteRead(slot, current, readAt)) return;
      if (!current) {
        if (snapshot) this.retireDraftIdentity(snapshot.id, conversationId, snapshot.revision);
        this.takeOver(slot, "");
        Object.assign(slot, {
          id: "",
          revision: "0",
          content: blankContent(),
          acknowledgedContent: blankContent(),
          acknowledgedAt: ++this.acknowledgementCounter,
          error: undefined,
        });
        this.events.changed();
        return;
      }
      if (this.shouldAdopt(slot, current)) this.applyAuthoritativeDraft(current, readAt, true);
    } catch {
      // The hydrated snapshot remains authoritative until a later host event arrives.
    }
  }

  private async verifyDisplacedIdentity(slot: DraftSlot, conversationId: string) {
    const session = this.sessionGeneration;
    const key = slot.key;
    const identity = slot.identity;
    const revision = slot.revision;
    const generation = slot.generation;
    const readAt = this.mark();
    try {
      const current = await this.loadDraft(conversationId);
      if (!current || !this.isCurrent(slot, key, session) || slot.identity !== identity || slot.revision !== revision || slot.generation !== generation || slot.acknowledgedAt > readAt) return;
      this.applyAuthoritativeDraft(current, readAt, true);
    } catch {
      // Keep the current draft until a later host update can be verified.
    }
  }

  private rekey(slot: DraftSlot, conversationId: string): boolean {
    const from = slot.key;
    if (!this.moveSlot(slot, conversationId)) return false;
    if (from !== conversationId) this.events.rekeyed(from, conversationId);
    return true;
  }

  /** Re-keys a slot without notifying the window; refuses a dirty destination. */
  private moveSlot(slot: DraftSlot, conversationId: string): boolean {
    const from = slot.key;
    if (from === conversationId) return true;
    const destination = this.slots.get(conversationId);
    // A held or sent-verifying destination is mid-send; replacing it would lose its settlement.
    if (destination && destination !== slot && (isDirty(destination) || destination.held || this.pendingSentVerification.has(destination.key))) {
      return false;
    }
    this.slots.delete(from);
    this.migrateRetained(from, conversationId);
    if (isLocalDraftKey(from)) this.aliases.set(from, conversationId);
    slot.key = conversationId;
    slot.conversationId = conversationId;
    this.slots.set(conversationId, slot);
    // A live slot's key never aliases elsewhere: the slot is the destination's identity now.
    this.aliases.delete(conversationId);
    this.hydrated.add(conversationId);
    return true;
  }

  private migrateRetained(from: string, to: string) {
    const retained = this.undoVersions.get(from);
    if (retained) {
      this.undoVersions.delete(from);
      this.undoVersions.set(to, retained);
    }
    const retainedCopy = this.retainedVersions.get(from);
    if (retainedCopy) {
      this.retainedVersions.delete(from);
      for (const content of retainedCopy) this.retainCopy(to, content);
    }
    if (this.reviewRequired.delete(from)) this.reviewRequired.add(to);
    const pending = this.pendingSentVerification.get(from);
    if (pending !== undefined) {
      this.pendingSentVerification.delete(from);
      this.pendingSentVerification.set(to, pending);
    }
  }

  private shouldAdopt(slot: Pick<DraftSlot, "id" | "revision">, incoming: Draft): boolean {
    if (slot.id !== incoming.id) return true;
    try {
      return BigInt(incoming.revision) > BigInt(slot.revision);
    } catch {
      return false;
    }
  }

  private isObsoleteRead(slot: DraftSlot, draft: Draft | undefined, readAt: number | undefined): boolean {
    return readAt !== undefined && readAt < slot.acknowledgedAt && (!draft || draft.id !== slot.id);
  }

  private nextIdentity(): string {
    return `draft-slot-${++this.identitySequence}`;
  }

  /** A host draft with another id (or none) takes the slot over, so reply selections made on the old draft stop matching. */
  private takeOver(slot: DraftSlot, id: string) {
    if (slot.id === id) return;
    if (slot.id) {
      const displaced = this.displacedDraftIds.get(slot.conversationId) ?? new Set<string>();
      displaced.add(slot.id);
      this.displacedDraftIds.set(slot.conversationId, displaced);
      slot.acknowledgedAt = ++this.acknowledgementCounter;
    }
    slot.identity = this.nextIdentity();
  }

  private installIdentity(slot: DraftSlot, draft: Draft) {
    Object.assign(slot, {
      id: draft.id,
      conversationId: draft.conversationId,
      revision: draft.revision,
    });
  }

  private hasRecoverableContent(draft: Draft) {
    const content = contentOf(draft);
    return Boolean(content.text || content.attachmentIds.length || content.recipientIds.length);
  }

  private isUnavailable(slot: DraftSlot) {
    return this.tombstones.has(slot.key) || this.slots.get(slot.key) !== slot;
  }

  private isCurrent(slot: DraftSlot, key: string, session: number): boolean {
    return session === this.sessionGeneration && this.slots.get(key) === slot && slot.key === key;
  }

  private retireIdentity(slot: DraftSlot) {
    this.retireDraftIdentity(slot.id, slot.conversationId, slot.revision);
  }

  private isRetiredInConversation(draft: Draft) {
    const retired = this.retiredDraftIds.get(draft.id);
    if (!retired || retired.conversationId !== draft.conversationId) return false;
    try {
      return BigInt(draft.revision) <= BigInt(retired.revision);
    } catch {
      return true;
    }
  }

  private retireDraftIdentity(id: string, conversationId: string, revision: string) {
    this.retiredDraftIds.set(id, { conversationId, revision });
  }
}
