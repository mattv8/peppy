import { afterEach, describe, expect, it, vi } from "vitest";
import { bridge, type Draft, type DraftInput } from "../bridge/bridge";
import { DraftStore } from "./DraftStore";

type BeginInput = Parameters<typeof bridge.begin_compose_intent>[0];
type EndInput = Parameters<typeof bridge.end_compose_intent>[0];

/** Replaces the two host calls DraftStore makes for compose intents. Unstubbed calls fail the test. */
const stubComposeHost = (handlers: { begin?: (input: BeginInput) => Promise<Draft>; end?: (input: EndInput) => Promise<Draft> }) => ({
  begin: vi.spyOn(bridge, "begin_compose_intent").mockImplementation(handlers.begin ?? (async () => { throw new Error("begin not expected"); })),
  end: vi.spyOn(bridge, "end_compose_intent").mockImplementation(handlers.end ?? (async () => { throw new Error("end not expected"); })),
});

/** Slot keys still held by the store; an alias leaves no key behind. */
const slotKeys = (store: DraftStore) => [...(store as unknown as { slots: Map<string, unknown> }).slots.keys()];

/**
 * Returns `conversation-one` to `origin` while `origin` holds unsaved text. The first save of that text fails, so the
 * destination stays dirty with an error; the host's return is then released by `finish`.
 */
const returnIntoDirtyOrigin = async () => {
  let finish!: (value: Draft) => void;
  const end = vi.fn(() => new Promise<Draft>(resolve => { finish = resolve; }));
  stubComposeHost({ end });
  const persist = vi.fn(async (input: DraftInput) => {
    if (input.text === "typed") throw { code: "offline", message: "Offline." };
    return draft({ ...input, revision: String(Number(input.expectedRevision) + 1) });
  });
  const store = new DraftStore(persist, events);
  store.adopt("conversation-one", draft({ text: "stored text" }));
  store.adopt("origin", draft({ id: "origin-draft", conversationId: "origin", text: "origin text", recipientIds: [] }));
  const outcome = store.endComposeIntent("conversation-one", "origin");
  await vi.waitFor(() => expect(end).toHaveBeenCalled());
  // Origin writes wait for the return, so the typing is observed as a pending edit, not awaited before the host replies.
  const typing = store.edit("origin", { text: "typed" });
  finish(draft({ id: "origin-draft", conversationId: "origin", revision: "2", text: "merged", recipientIds: [] }));
  return { store, persist, outcome: await outcome, typing };
};

describe("compose intent", () => {
  afterEach(() => {
    vi.restoreAllMocks();
  });

  it("ends only the expected draft identity", async () => {
    const { end } = stubComposeHost({ end: async () => draft({ id: "replacement", revision: "2" }) });
    const store = new DraftStore(async () => draft(), events);
    store.adopt("conversation-one", draft({ id: "original" }));
    const original = store.get("conversation-one")!.identity;
    store.adopt("conversation-one", draft({ id: "replacement" }));
    const replacement = store.get("conversation-one")!.identity;

    expect(await store.endComposeIntent("conversation-one", undefined, original)).toEqual({ ok: true });
    expect(end).not.toHaveBeenCalled();
    expect(await store.endComposeIntent("conversation-one", undefined, replacement)).toEqual({ ok: true });
    expect(end).toHaveBeenCalledOnce();
    expect(end).toHaveBeenCalledWith(expect.objectContaining({ id: "replacement" }));
  });

  it("keeps authoritative recipients and route when text is edited during begin", async () => {
    let finish!: (draft: Draft) => void;
    const begin = vi.fn(() => new Promise<Draft>(resolve => { finish = resolve; }));
    const persist = vi.fn(async (input: DraftInput) => draft({ ...input, revision: "4" }));
    stubComposeHost({ begin });
    const store = new DraftStore(persist, events);
    store.adopt("conversation-one", draft({ recipientIds: [] }));
    const pending = store.beginComposeIntent("conversation-one", ["alice"]);
    await vi.waitFor(() => expect(begin).toHaveBeenCalled());
    const edit = store.edit("conversation-one", { text: "newer" });
    finish(draft({ revision: "3", recipientIds: ["alice"], gatewayId: "gateway-two", simId: "sim-two" }));
    await pending;
    await edit;
    expect(persist.mock.calls.at(-1)?.[0]).toMatchObject({ text: "newer", recipientIds: ["alice"], gatewayId: "gateway-two", simId: "sim-two", expectedRevision: "3" });
  });

  it("retains a concurrent edit for review after returning to an origin", async () => {
    let finish!: (draft: Draft) => void;
    const end = vi.fn(() => new Promise<Draft>(resolve => { finish = resolve; }));
    const persist = vi.fn(async (input: DraftInput) => draft({ ...input, revision: "4" }));
    stubComposeHost({ end });
    const store = new DraftStore(persist, events);
    store.adopt("conversation-one", draft({ recipientIds: ["alice"] }));
    const pending = store.endComposeIntent("conversation-one", "origin");
    await vi.waitFor(() => expect(end).toHaveBeenCalled());
    const edit = store.edit("conversation-one", { text: "newer" });
    finish(draft({ id: "origin-draft", conversationId: "origin", revision: "3", text: "merged", recipientIds: [] }));
    expect(await pending).toMatchObject({ ok: false, reviewRequired: true, key: "origin" });
    await edit;
    expect(store.get("origin")?.content).toMatchObject({ text: "merged", recipientIds: [] });
    expect(store.retainedTexts("origin")).toContain("newer");
    expect(persist).not.toHaveBeenCalled();
  });

  it("keeps an attachment added during a return that the host reply does not carry, and writes it against the returned draft", async () => {
    const endReply = deferred<Draft>();
    const followUp = deferred<Draft>();
    const { end } = stubComposeHost({ end: () => endReply.promise });
    const persist = vi.fn((input: DraftInput) => (persist.mock.calls.length === 1 ? followUp.promise : Promise.resolve(draft({ ...input, revision: "9" }))));
    const store = new DraftStore(persist, events);
    store.adopt("conversation-one", draft({ text: "stored text" }));
    store.adopt("origin", draft({ id: "origin-draft", conversationId: "origin", text: "stored text", recipientIds: [], revision: "1" }));
    const pending = store.endComposeIntent("conversation-one", "origin");
    await vi.waitFor(() => expect(end).toHaveBeenCalledTimes(1));

    const attached = store.edit("conversation-one", { attachmentIds: ["file-new"] });
    endReply.resolve(draft({ id: "origin-draft", conversationId: "origin", text: "stored text", attachmentIds: [], recipientIds: [], revision: "2" }));
    expect(await pending).toMatchObject({ ok: false, reviewRequired: true, key: "origin" });
    await drainMicrotasks();
    expect(persist).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ id: "origin-draft", conversationId: "origin", text: "stored text", attachmentIds: ["file-new"], expectedRevision: "2" }));

    let attachedSettled = false;
    void attached.then(() => { attachedSettled = true; });
    await drainMicrotasks();
    expect(attachedSettled).toBe(false);
    followUp.resolve(draft({ id: "origin-draft", conversationId: "origin", text: "stored text", attachmentIds: ["file-new"], recipientIds: [], revision: "3" }));
    expect(await attached).toEqual({ ok: true });
    expect(persist).toHaveBeenCalledTimes(1);
  });

  it("keeps a text and an attachment added during a return: the reply's text is live, the local text is the retained copy, and the file is written", async () => {
    const endReply = deferred<Draft>();
    const followUp = deferred<Draft>();
    const { end } = stubComposeHost({ end: () => endReply.promise });
    const persist = vi.fn((input: DraftInput) => (persist.mock.calls.length === 1 ? followUp.promise : Promise.resolve(draft({ ...input, revision: "9" }))));
    const store = new DraftStore(persist, events);
    store.adopt("conversation-one", draft({ text: "stored text" }));
    store.adopt("origin", draft({ id: "origin-draft", conversationId: "origin", text: "stored text", recipientIds: [], revision: "1" }));
    const pending = store.endComposeIntent("conversation-one", "origin");
    await vi.waitFor(() => expect(end).toHaveBeenCalledTimes(1));

    const edited = store.edit("conversation-one", { text: "newer text", attachmentIds: ["file-new"] });
    endReply.resolve(draft({ id: "origin-draft", conversationId: "origin", text: "stored text", attachmentIds: [], recipientIds: [], revision: "2" }));
    expect(await pending).toMatchObject({ ok: false, reviewRequired: true, key: "origin" });
    await drainMicrotasks();
    expect(persist).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ id: "origin-draft", conversationId: "origin", text: "stored text", attachmentIds: ["file-new"], expectedRevision: "2" }));
    expect(store.retainedTexts("origin")).toContain("newer text");

    followUp.resolve(draft({ id: "origin-draft", conversationId: "origin", text: "stored text", attachmentIds: ["file-new"], recipientIds: [], revision: "3" }));
    expect(await edited).toEqual({ ok: true });
  });

  it("a text-only change during a return stays a retained copy with no follow-up write (guard)", async () => {
    const endReply = deferred<Draft>();
    const { end } = stubComposeHost({ end: () => endReply.promise });
    const persist = vi.fn(async (input: DraftInput) => draft({ ...input, revision: "9" }));
    const store = new DraftStore(persist, events);
    store.adopt("conversation-one", draft({ text: "stored text" }));
    store.adopt("origin", draft({ id: "origin-draft", conversationId: "origin", text: "stored text", recipientIds: [], revision: "1" }));
    const pending = store.endComposeIntent("conversation-one", "origin");
    await vi.waitFor(() => expect(end).toHaveBeenCalledTimes(1));

    const edited = store.edit("conversation-one", { text: "newer text" });
    endReply.resolve(draft({ id: "origin-draft", conversationId: "origin", text: "stored text", attachmentIds: [], recipientIds: [], revision: "2" }));
    expect(await pending).toMatchObject({ ok: false, reviewRequired: true, key: "origin" });
    expect(await edited).toEqual({ ok: true });
    expect(persist).not.toHaveBeenCalled();
    expect(store.retainedTexts("origin")).toContain("newer text");
  });

  it("keeps an attachment added during a return when the redirect folds the source first, and writes it against the survivor", async () => {
    const endReply = deferred<Draft>();
    const followUp = deferred<Draft>();
    const { end } = stubComposeHost({ end: () => endReply.promise });
    const persist = vi.fn((input: DraftInput) => (persist.mock.calls.length === 1 ? followUp.promise : Promise.resolve(draft({ ...input, revision: "9" }))));
    const store = new DraftStore(persist, events);
    store.adopt("conversation-one", draft({ text: "stored text" }));
    store.adopt("origin", draft({ id: "origin-draft", conversationId: "origin", text: "stored text", recipientIds: [], revision: "1" }));
    const pending = store.endComposeIntent("conversation-one", "origin");
    await vi.waitFor(() => expect(end).toHaveBeenCalledTimes(1));

    const attached = store.edit("conversation-one", { attachmentIds: ["file-new"] });
    store.followMerge("conversation-one", "origin");
    endReply.resolve(draft({ id: "origin-draft", conversationId: "origin", text: "stored text", attachmentIds: [], recipientIds: [], revision: "2" }));
    expect(await pending).toMatchObject({ ok: false, reviewRequired: true, key: "origin" });
    await drainMicrotasks();
    expect(persist).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ id: "origin-draft", conversationId: "origin", text: "stored text", attachmentIds: ["file-new"], expectedRevision: "2" }));

    let attachedSettled = false;
    void attached.then(() => { attachedSettled = true; });
    await drainMicrotasks();
    expect(attachedSettled).toBe(false);
    followUp.resolve(draft({ id: "origin-draft", conversationId: "origin", text: "stored text", attachmentIds: ["file-new"], recipientIds: [], revision: "3" }));
    expect(await attached).toEqual({ ok: true });
    expect(persist).toHaveBeenCalledTimes(1);
  });

  it("keeps a text and an attachment added during a return when the redirect folds the source first: the reply's text is live, the local text is the retained copy, and the file is written", async () => {
    const endReply = deferred<Draft>();
    const followUp = deferred<Draft>();
    const { end } = stubComposeHost({ end: () => endReply.promise });
    const persist = vi.fn((input: DraftInput) => (persist.mock.calls.length === 1 ? followUp.promise : Promise.resolve(draft({ ...input, revision: "9" }))));
    const store = new DraftStore(persist, events);
    store.adopt("conversation-one", draft({ text: "stored text" }));
    store.adopt("origin", draft({ id: "origin-draft", conversationId: "origin", text: "stored text", recipientIds: [], revision: "1" }));
    const pending = store.endComposeIntent("conversation-one", "origin");
    await vi.waitFor(() => expect(end).toHaveBeenCalledTimes(1));

    const edited = store.edit("conversation-one", { text: "newer text", attachmentIds: ["file-new"] });
    store.followMerge("conversation-one", "origin");
    endReply.resolve(draft({ id: "origin-draft", conversationId: "origin", text: "stored text", attachmentIds: [], recipientIds: [], revision: "2" }));
    expect(await pending).toMatchObject({ ok: false, reviewRequired: true, key: "origin" });
    await drainMicrotasks();
    expect(persist).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ id: "origin-draft", conversationId: "origin", text: "stored text", attachmentIds: ["file-new"], expectedRevision: "2" }));
    expect(store.retainedTexts("origin")).toContain("newer text");

    followUp.resolve(draft({ id: "origin-draft", conversationId: "origin", text: "stored text", attachmentIds: ["file-new"], recipientIds: [], revision: "3" }));
    expect(await edited).toEqual({ ok: true });
  });

  it("a redirect that folds the source during a return with no change in the call writes nothing more (guard)", async () => {
    const endReply = deferred<Draft>();
    const { end } = stubComposeHost({ end: () => endReply.promise });
    const persist = vi.fn(async (input: DraftInput) => draft({ ...input, revision: "9" }));
    const store = new DraftStore(persist, events);
    store.adopt("conversation-one", draft({ text: "stored text" }));
    store.adopt("origin", draft({ id: "origin-draft", conversationId: "origin", text: "stored text", recipientIds: [], revision: "1" }));
    const pending = store.endComposeIntent("conversation-one", "origin");
    await vi.waitFor(() => expect(end).toHaveBeenCalledTimes(1));

    store.followMerge("conversation-one", "origin");
    endReply.resolve(draft({ id: "origin-draft", conversationId: "origin", text: "stored text", attachmentIds: [], recipientIds: [], revision: "2" }));
    await pending;
    await drainMicrotasks();
    expect(persist).not.toHaveBeenCalled();
  });

  it("a flag-only end folded by a redirect during the call keeps the pre-return save path: an attachment added during the call stays a retained copy", async () => {
    const endReply = deferred<Draft>();
    const { end } = stubComposeHost({ end: () => endReply.promise });
    const persist = vi.fn(async (input: DraftInput) => draft({ ...input, revision: "9" }));
    const store = new DraftStore(persist, events);
    store.adopt("conversation-one", draft({ id: "draft-one", text: "stored text", recipientIds: [], revision: "1" }));
    store.adopt("conversation-two", draft({ id: "draft-two", conversationId: "conversation-two", text: "two", recipientIds: [], revision: "1" }));
    const pending = store.endComposeIntent("conversation-one");
    await vi.waitFor(() => expect(end).toHaveBeenCalledTimes(1));

    const attached = store.edit("conversation-one", { attachmentIds: ["file-new"] });
    store.followMerge("conversation-one", "conversation-two");
    endReply.resolve(draft({ id: "draft-one", conversationId: "conversation-two", text: "stored text", attachmentIds: [], recipientIds: [], revision: "2" }));
    expect(await pending).toMatchObject({ ok: false, reviewRequired: true, key: "conversation-two" });
    expect(await attached).toEqual({ ok: true });
    await drainMicrotasks();
    expect(persist).not.toHaveBeenCalled();
    expect(store.get("conversation-two")).toMatchObject({ id: "draft-two", content: { attachmentIds: [] } });
    expect(store.retainedTexts("conversation-two")).toContain("stored text");
  });

  it("a begin folded by a redirect during the call keeps the pre-return save path: an attachment added during the call stays a retained copy", async () => {
    const beginReply = deferred<Draft>();
    const { begin } = stubComposeHost({ begin: () => beginReply.promise });
    const persist = vi.fn(async (input: DraftInput) => draft({ ...input, revision: "9" }));
    const store = new DraftStore(persist, events);
    store.adopt("conversation-one", draft({ id: "draft-one", text: "stored text", recipientIds: [], revision: "1" }));
    store.adopt("conversation-two", draft({ id: "draft-two", conversationId: "conversation-two", text: "two", recipientIds: [], revision: "1" }));
    const pending = store.beginComposeIntent("conversation-one", ["alice"]);
    await vi.waitFor(() => expect(begin).toHaveBeenCalledTimes(1));

    const attached = store.edit("conversation-one", { attachmentIds: ["file-new"] });
    store.followMerge("conversation-one", "conversation-two");
    beginReply.resolve(draft({ id: "draft-one", conversationId: "conversation-two", text: "stored text", attachmentIds: [], recipientIds: ["alice"], revision: "2" }));
    expect(await pending).toMatchObject({ ok: false, reviewRequired: true, key: "conversation-two" });
    expect(await attached).toEqual({ ok: true });
    await drainMicrotasks();
    expect(persist).not.toHaveBeenCalled();
    expect(store.get("conversation-two")).toMatchObject({ id: "draft-two", content: { attachmentIds: [] } });
    expect(store.retainedTexts("conversation-two")).toContain("stored text");
  });

  it("flushes edits before beginning and adopts the returned recipients and revision", async () => {
    const order: string[] = [];
    const persist = vi.fn(async (input: DraftInput) => {
      order.push("save");
      return draft({ ...input, revision: "2" });
    });
    const begin = vi.fn(async () => {
      order.push("begin");
      return draft({ revision: "3", text: "edited", recipientIds: ["alice"] });
    });
    stubComposeHost({ begin });
    const store = new DraftStore(persist, events);
    store.adopt("conversation-one", draft());
    void store.edit("conversation-one", { text: "edited" });
    expect(await store.beginComposeIntent("conversation-one", ["alice"])).toMatchObject({ ok: true });
    expect(order).toEqual(["save", "begin"]);
    expect(store.get("conversation-one")).toMatchObject({ revision: "3", content: { text: "edited", recipientIds: ["alice"] } });
  });

  it("does not end a draft without a host identity", async () => {
    const { end } = stubComposeHost({});
    const store = new DraftStore(async () => draft(), events);
    store.adopt("conversation-one", undefined);
    expect(await store.endComposeIntent("conversation-one")).toEqual({ ok: true });
    expect(end).not.toHaveBeenCalled();
  });

  it("rekeys the returned draft exactly once", async () => {
    const rekeyed = vi.fn();
    const end = vi.fn(async () => draft({ id: "origin", conversationId: "origin", revision: "8", recipientIds: [] }));
    stubComposeHost({ end });
    const store = new DraftStore(async () => draft(), { changed: () => {}, rekeyed });
    store.adopt("conversation-one", draft());
    expect(await store.endComposeIntent("conversation-one", "origin")).toEqual({ ok: true });
    expect(store.get("origin")).toMatchObject({ id: "origin", revision: "8", content: { recipientIds: [] } });
    expect(rekeyed).toHaveBeenCalledExactlyOnceWith("conversation-one", "origin");
  });

  it.each(["stale-draft", "draft-moved"])("leaves the slot intact on %s", async code => {
    stubComposeHost({ end: async () => { throw { code, message: "changed" }; } });
    const store = new DraftStore(async () => draft(), events);
    store.adopt("conversation-one", draft());
    expect(await store.endComposeIntent("conversation-one")).toMatchObject({ ok: false, code });
    expect(store.get("conversation-one")).toMatchObject({ id: "draft-one", revision: "1", content: { text: "stored text" } });
  });

  it("refuses a return to a dirty destination before calling the host", async () => {
    const { end } = stubComposeHost({ end: () => new Promise<Draft>(() => {}) });
    // The destination's save fails, so the return is refused after the destination's flush, before the host call.
    const store = new DraftStore(async () => { throw { code: "offline", message: "Offline." }; }, events);
    store.adopt("conversation-one", draft());
    store.adopt("origin", draft({ id: "origin-draft", conversationId: "origin" }));
    void store.edit("origin", { text: "unsaved" });
    expect((await store.endComposeIntent("conversation-one", "origin")).ok).toBe(false);
    expect(end).not.toHaveBeenCalled();
    expect(store.get("origin")?.content.text).toBe("unsaved");
  });

  it("retains source content for review when the destination becomes dirty during a return", async () => {
    let finish!: (value: Draft) => void;
    const end = vi.fn(() => new Promise<Draft>(resolve => { finish = resolve; }));
    stubComposeHost({ end });
    const store = new DraftStore(() => new Promise<Draft>(() => {}), events);
    store.adopt("conversation-one", draft());
    store.adopt("origin", draft({ id: "origin-draft", conversationId: "origin" }));
    const pending = store.endComposeIntent("conversation-one", "origin");
    await vi.waitFor(() => expect(end).toHaveBeenCalled());
    void store.edit("origin", { text: "unsaved" });
    finish(draft({ id: "origin-draft", conversationId: "origin", revision: "2" }));
    expect(await pending).toMatchObject({ ok: false, reviewRequired: true });
    expect(store.get("origin")?.content.text).toBe("unsaved");
    expect(store.retainedTexts("origin")).toContain("stored text");
  });

  it("retires the displaced draft identity under the old conversation when a return succeeds", async () => {
    stubComposeHost({ end: async () => draft({ id: "origin-draft", conversationId: "origin", revision: "2", recipientIds: [] }) });
    const store = new DraftStore(async () => draft(), events);
    store.adopt("conversation-one", draft({ text: "stored text" }));
    expect(await store.endComposeIntent("conversation-one", "origin")).toEqual({ ok: true });
    expect(store.get("origin")).toMatchObject({ id: "origin-draft", content: { text: "stored text" } });

    // A later host copy of the displaced draft under its old conversation is ignored by adopt, and the source key does not re-adopt it.
    store.adopt("conversation-one", draft({ id: "draft-one", revision: "1", text: "zombie" }));
    expect(store.get("conversation-one")?.id ?? "").not.toBe("draft-one");

    expect(store.get("conversation-one")?.content.text).not.toBe("zombie");
    expect(store.get("origin")?.content.text).toBe("stored text");
  });

  it("keeps the destination's newer text and base, and retains the source copy for review", async () => {
    const { store, outcome } = await returnIntoDirtyOrigin();

    expect(outcome).toEqual({
      ok: false,
      error: "Draft changed in another window. Review the retained text before sending.",
      reviewRequired: true,
      key: "origin",
    });
    expect(store.get("origin")).toMatchObject({ id: "origin-draft", revision: "1", content: { text: "typed" } });
    expect(store.retainedTexts("origin")).toEqual(["stored text"]);
  });

  it("aliases the old key to the destination and leaves no orphan source slot", async () => {
    const { store } = await returnIntoDirtyOrigin();

    expect(store.resolve("conversation-one")).toBe("origin");
    expect(store.get("conversation-one")).toBe(store.get("origin"));
    expect(slotKeys(store)).not.toContain("conversation-one");
  });

  it("retires the old draft id so a later host copy of it is ignored", async () => {
    const { store, persist } = await returnIntoDirtyOrigin();
    await store.edit("origin", { text: "typed again" });
    expect(persist).toHaveBeenLastCalledWith(expect.objectContaining({ id: "origin-draft", conversationId: "origin", text: "typed again", expectedRevision: "1" }));

    store.applyAuthoritative(draft({ id: "draft-one", conversationId: "conversation-one", revision: "1", text: "zombie" }));

    expect(store.get("origin")?.content.text).toBe("typed again");
  });

  it("saves the destination's next edit against its own draft id and base", async () => {
    const { store, persist } = await returnIntoDirtyOrigin();
    persist.mockClear();

    await store.edit("origin", { text: "typed again" });

    expect(persist).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ id: "origin-draft", conversationId: "origin", expectedRevision: "1" }));
  });

  it("does not mark an edit made during the pre-operation save as saved", async () => {
    const begin = vi.fn(async () => draft({ revision: "3", recipientIds: ["alice"] }));
    stubComposeHost({ begin });
    let edited = false;
    const persist = vi.fn(async (input: DraftInput) => {
      if (!edited) {
        edited = true;
        void store.edit("conversation-one", { text: "during save" });
      }
      return draft({ ...input, revision: String(Number(input.expectedRevision) + 1) });
    });
    const store = new DraftStore(persist, events);
    store.adopt("conversation-one", draft());
    // Make the slot dirty after the flush and before the intent call, so the pre-operation save runs inside the intent.
    const flush = store.flush.bind(store);
    vi.spyOn(store, "flush").mockImplementation(async key => {
      const outcome = await flush(key);
      store.get(key)!.generation += 1;
      return outcome;
    });

    expect(await store.beginComposeIntent("conversation-one", ["alice"])).toMatchObject({ ok: false });
    expect(begin).not.toHaveBeenCalled();
    await vi.waitFor(() => expect(persist).toHaveBeenCalledTimes(2));
    expect(persist.mock.calls[1]?.[0]).toMatchObject({ text: "during save", expectedRevision: "2" });
    expect(store.get("conversation-one")).toMatchObject({ revision: "3", content: { text: "during save" } });
  });

  it("does not let an older begin response roll back a host draft event applied during the call", async () => {
    let finish!: (draft: Draft) => void;
    const begin = vi.fn(() => new Promise<Draft>(resolve => { finish = resolve; }));
    stubComposeHost({ begin });
    const store = new DraftStore(async (input: DraftInput) => draft(input), events);
    store.adopt("conversation-one", draft({ recipientIds: [] }));
    const pending = store.beginComposeIntent("conversation-one", ["alice"]);
    await vi.waitFor(() => expect(begin).toHaveBeenCalled());

    store.applyAuthoritative(draft({ revision: "5", text: "host newer", recipientIds: ["bob"] }));
    finish(draft({ revision: "3", text: "stored text", recipientIds: ["alice"] }));

    expect(await pending).toMatchObject({ ok: false, reviewRequired: true });
    expect(store.get("conversation-one")).toMatchObject({ revision: "5", content: { text: "host newer", recipientIds: ["bob"] } });
  });

  it("accepts a begin response at the revision a concurrent refresh already applied", async () => {
    let finish!: (draft: Draft) => void;
    const begin = vi.fn(() => new Promise<Draft>(resolve => { finish = resolve; }));
    stubComposeHost({ begin });
    const store = new DraftStore(async (input: DraftInput) => draft(input), events);
    store.adopt("conversation-one", draft({ recipientIds: [] }));
    const pending = store.beginComposeIntent("conversation-one", ["alice"]);
    await vi.waitFor(() => expect(begin).toHaveBeenCalled());

    store.applyAuthoritative(draft({ revision: "2", recipientIds: ["alice"] }));
    finish(draft({ revision: "2", recipientIds: ["alice"] }));

    expect(await pending).toMatchObject({ ok: true });
    expect(store.get("conversation-one")).toMatchObject({ revision: "2", content: { recipientIds: ["alice"] } });
  });

  it("accepts a flag-only end response that keeps the revision, which native never changes", async () => {
    let finish!: (draft: Draft) => void;
    const end = vi.fn(() => new Promise<Draft>(resolve => { finish = resolve; }));
    stubComposeHost({ end });
    const store = new DraftStore(async (input: DraftInput) => draft(input), events);
    store.adopt("conversation-one", draft({ recipientIds: ["alice"] }));
    const pending = store.endComposeIntent("conversation-one");
    await vi.waitFor(() => expect(end).toHaveBeenCalled());

    finish(draft({ revision: "1", recipientIds: ["alice"] }));

    expect(await pending).toEqual({ ok: true });
    expect(store.get("conversation-one")?.revision).toBe("1");
  });

  it.each(["begin", "end"] as const)("does not adopt an older %s response over a newer refresh", async kind => {
    let finish!: (draft: Draft) => void;
    const pending = new Promise<Draft>(resolve => { finish = resolve; });
    stubComposeHost({ begin: kind === "begin" ? () => pending : undefined, end: kind === "end" ? () => pending : undefined });
    const store = new DraftStore(async (input: DraftInput) => draft(input), events);
    store.adopt("conversation-one", draft({ recipientIds: ["alice"] }));
    const outcome = kind === "begin" ? store.beginComposeIntent("conversation-one", ["alice"]) : store.endComposeIntent("conversation-one");
    await vi.waitFor(() => expect(kind === "begin" ? vi.mocked(bridge.begin_compose_intent) : vi.mocked(bridge.end_compose_intent)).toHaveBeenCalled());

    store.applyAuthoritative(draft({ revision: "5", recipientIds: ["bob"] }));
    finish(draft({ revision: "3", recipientIds: ["alice"] }));

    expect(await outcome).toMatchObject({ ok: false, reviewRequired: true });
    expect(store.get("conversation-one")).toMatchObject({ revision: "5", content: { recipientIds: ["bob"] } });
  });

  it("fails an intent call that throws without a code and leaves the slot intact", async () => {
    stubComposeHost({ begin: async () => { throw new Error("socket closed"); }, end: async () => { throw new Error("socket closed"); } });
    const store = new DraftStore(async () => draft(), events);
    store.adopt("conversation-one", draft());

    expect(await store.beginComposeIntent("conversation-one", ["alice"])).toEqual({ ok: false, error: "socket closed" });
    expect(await store.endComposeIntent("conversation-one")).toEqual({ ok: false, error: "socket closed" });
    expect(store.get("conversation-one")).toMatchObject({ id: "draft-one", revision: "1", content: { text: "stored text", recipientIds: ["+15550001"] } });
  });

  it("serializes two concurrent flag-only ends: the second host call starts only after the first settles", async () => {
    const first = deferred<Draft>();
    const end = vi.fn((input: EndInput) => (end.mock.calls.length === 1 ? first.promise : Promise.resolve(draft({ id: input.id, conversationId: input.conversationId, revision: input.expectedRevision }))));
    stubComposeHost({ end });
    const store = new DraftStore(async () => draft(), events);
    store.adopt("conversation-one", draft());

    const firstEnd = store.endComposeIntent("conversation-one");
    const secondEnd = store.endComposeIntent("conversation-one");
    await vi.waitFor(() => expect(end).toHaveBeenCalledTimes(1));
    // Lets the second call reach the queue while the first reply is held: it must still wait for that reply.
    await drainMicrotasks();
    expect(end).toHaveBeenCalledTimes(1);
    first.resolve(draft({ revision: "1" }));

    expect(await firstEnd).toEqual({ ok: true });
    expect(await secondEnd).toEqual({ ok: true });
    expect(end.mock.calls.map(([input]) => input.expectedRevision)).toEqual(["1", "1"]);
    expect(store.get("conversation-one")?.revision).toBe("1");
  });

  it("makes a repeated return a no-op once the first return has moved the draft", async () => {
    const end = vi.fn(async () => draft({ id: "origin-draft", conversationId: "origin", revision: "2", recipientIds: [] }));
    stubComposeHost({ end });
    const store = new DraftStore(async () => draft(), events);
    store.adopt("conversation-one", draft());

    const outcomes = await Promise.all([store.endComposeIntent("conversation-one", "origin"), store.endComposeIntent("conversation-one", "origin")]);

    expect(outcomes).toEqual([{ ok: true }, { ok: true }]);
    expect(end).toHaveBeenCalledTimes(1);
  });

  it("refuses a held draft before calling the host", async () => {
    const { begin, end } = stubComposeHost({});
    const store = new DraftStore(async () => draft(), events);
    store.adopt("conversation-one", draft());
    store.hold("conversation-one");

    expect(await store.beginComposeIntent("conversation-one", ["alice"])).toMatchObject({ ok: false, error: expect.stringContaining("send is in progress") });
    expect(await store.endComposeIntent("conversation-one")).toMatchObject({ ok: false, error: expect.stringContaining("send is in progress") });
    expect(begin).not.toHaveBeenCalled();
    expect(end).not.toHaveBeenCalled();
  });
});

describe("DraftStore merge follow", () => {
  it("moves a clean source draft to the survivor without a rekey notification", () => {
    const rekeyed = vi.fn();
    const store = new DraftStore(async () => { throw new Error("not expected"); }, { changed: () => {}, rekeyed });
    store.adopt("conversation-one", draft({ text: "source text" }));

    store.followMerge("conversation-one", "conversation-two");

    expect(store.resolve("conversation-one")).toBe("conversation-two");
    expect(store.get("conversation-one")).toBe(store.get("conversation-two"));
    expect(store.get("conversation-two")?.content.text).toBe("source text");
    expect(store.get("conversation-two")?.conversationId).toBe("conversation-two");
    expect(rekeyed).not.toHaveBeenCalled();
  });

  it("keeps unsaved source text as a reviewed copy on a survivor with its own content", () => {
    const notices: Array<[string, string]> = [];
    const store = new DraftStore(
      () => new Promise<Draft>(() => {}),
      { changed: () => {}, rekeyed: () => {}, notice: (key, event) => notices.push([key, event]) },
    );
    store.adopt("conversation-one", draft({ text: "source text" }));
    store.adopt("conversation-two", draft({ id: "draft-two", conversationId: "conversation-two", text: "survivor text" }));
    void store.edit("conversation-one", { text: "source typed" });
    void store.edit("conversation-two", { text: "survivor typed" });

    store.followMerge("conversation-one", "conversation-two");

    expect(store.resolve("conversation-one")).toBe("conversation-two");
    expect(store.get("conversation-two")?.content.text).toBe("survivor typed");
    expect(store.retainedTexts("conversation-two")).toEqual(["source typed"]);
    expect(store.hasUndo("conversation-two")).toBe(false);
    expect(notices).toContainEqual(["conversation-two", "moved"]);
  });

  it("drops a clean source without overwriting or noticing the survivor", () => {
    const notices: Array<[string, string]> = [];
    const store = new DraftStore(
      async () => draft(),
      { changed: () => {}, rekeyed: () => {}, notice: (key, event) => notices.push([key, event]) },
    );
    store.adopt("conversation-one", draft({ text: "stored source" }));
    store.adopt("conversation-two", draft({ id: "draft-two", conversationId: "conversation-two", text: "survivor text" }));

    store.followMerge("conversation-one", "conversation-two");

    expect(store.get("conversation-two")?.content.text).toBe("survivor text");
    expect(store.get("conversation-two")?.id).toBe("draft-two");
    expect(store.retainedTexts("conversation-two")).toEqual([]);
    expect(notices).toEqual([]);
  });
});

const draft = (overrides: Partial<Draft> = {}): Draft => ({
  id: "draft-one",
  conversationId: "conversation-one",
  text: "stored text",
  recipientIds: ["+15550001"],
  attachmentIds: [],
  revision: "1",
  ...overrides,
});

const events = { changed: () => {}, rekeyed: () => {} };

describe("send-clear proof", () => {
  it.each(["stale-draft", "draft-moved"])("keeps an uncertain successor active on first %s without overwriting the remote", async (code) => {
    const original = draft({ text: "original", attachmentIds: ["old"] });
    const remote = draft({ revision: "2", text: "other window", attachmentIds: ["old"] });
    const persist = vi.fn(async (input: DraftInput) => {
      if (input.expectedRevision === "1") throw { code, details: { conversationId: "conversation-one" } };
      return draft({ ...input, revision: "3" });
    });
    const store = new DraftStore(persist, events, async () => remote);
    store.adopt("conversation-one", original);
    const content = store.get("conversation-one")!.content;
    store.hold("conversation-one");
    store.clearForSend("conversation-one");
    await store.edit("conversation-one", { text: "", attachmentIds: ["new"] });
    store.preserveUnconfirmedSend("conversation-one", content);
    store.release("conversation-one");
    expect((await store.flush("conversation-one")).ok).toBe(false);
    expect(persist).toHaveBeenCalledTimes(1);
    expect(store.get("conversation-one")?.content).toMatchObject({ text: "", attachmentIds: ["new"] });
    expect((await store.retry("conversation-one")).ok).toBe(false);
  });

  it("uses verified prepared submission revision only with exact clear proof", async () => {
    const original = draft({ attachmentIds: ["old"] });
    const persist = vi.fn(async (input: DraftInput) => {
      if (input.expectedRevision === "2") throw { code: "draft-cleared-by-send", currentRevision: "3" };
      if (input.expectedRevision === "3") return draft({ ...input, revision: "4" });
      throw { code: "stale-draft" };
    });
    const store = new DraftStore(persist, events, async () => draft({ revision: "3", text: "", attachmentIds: [] }));
    store.adopt("conversation-one", original);
    const content = store.get("conversation-one")!.content;
    store.hold("conversation-one");
    store.clearForSend("conversation-one");
    await store.edit("conversation-one", { text: "successor", attachmentIds: ["new"] });
    store.preserveUnconfirmedSend("conversation-one", content, "2");
    store.release("conversation-one");
    await store.flush("conversation-one");
    expect(persist.mock.calls.map(([input]) => input.expectedRevision)).toEqual(["2", "3"]);
    expect(store.get("conversation-one")?.content).toMatchObject({ text: "successor", attachmentIds: ["new"] });
  });

  it.each(["", "0", "01", "-1", "1.0", "garbage"])("ignores invalid submitted revision %s", async (revision) => {
    const persist = vi.fn(async (_input: DraftInput) => { throw { code: "stale-draft" }; });
    const store = new DraftStore(persist, events, async () => draft({ revision: "2", text: "remote" }));
    store.adopt("conversation-one", draft());
    const content = store.get("conversation-one")!.content;
    store.hold("conversation-one");
    store.clearForSend("conversation-one");
    await store.edit("conversation-one", { text: "successor" });
    store.preserveUnconfirmedSend("conversation-one", content, revision);
    store.release("conversation-one");
    await store.flush("conversation-one");
    expect(persist.mock.calls[0][0].expectedRevision).toBe("1");
    expect(persist).toHaveBeenCalledTimes(1);
    expect(store.get("conversation-one")?.content.text).toBe("successor");
  });

  it("does not use a submitted revision older than the attempted draft", async () => {
    const persist = vi.fn(async (_input: DraftInput) => { throw { code: "stale-draft" }; });
    const store = new DraftStore(persist, events);
    store.adopt("conversation-one", draft({ revision: "5" }));
    const content = store.get("conversation-one")!.content;
    store.hold("conversation-one");
    store.clearForSend("conversation-one");
    await store.edit("conversation-one", { text: "successor" });
    store.preserveUnconfirmedSend("conversation-one", content, "4");
    store.release("conversation-one");
    await store.flush("conversation-one");
    expect(persist.mock.calls.map(([input]) => input.expectedRevision)).toEqual(["5"]);
    expect(store.get("conversation-one")?.content.text).toBe("successor");
  });

  it("does not rebase an ordinary edit on a send-clear error", async () => {
    const persist = vi.fn(async () => { throw { code: "draft-cleared-by-send", details: { currentRevision: "2" } }; });
    const store = new DraftStore(persist, events);
    store.adopt("conversation-one", draft());
    const result = await store.edit("conversation-one", { text: "ordinary edit" });
    expect(result.ok).toBe(false);
    expect(persist).toHaveBeenCalledTimes(1);
    expect(store.get("conversation-one")?.content.text).toBe("ordinary edit");
    expect(store.get("conversation-one")?.revision).toBe("1");
  });

  it("does not overwrite a structural change after the proven clear revision", async () => {
    const original = draft({ attachmentIds: ["old"] });
    const remote = draft({ revision: "3", text: "remote", attachmentIds: ["remote"] });
    const persist = vi.fn(async (input: DraftInput) => {
      if (input.expectedRevision === "1")
        throw { code: "draft-cleared-by-send", details: { currentRevision: "2" } };
      throw { code: "stale-draft" };
    });
    const store = new DraftStore(persist, events, async () => remote);
    store.adopt("conversation-one", original);
    const content = store.get("conversation-one")!.content;
    store.hold("conversation-one");
    store.clearForSend("conversation-one");
    await store.edit("conversation-one", { text: "successor", attachmentIds: ["new"] });
    store.preserveUnconfirmedSend("conversation-one", content);
    store.release("conversation-one");
    await store.flush("conversation-one");
    expect(persist.mock.calls.map(([input]) => input.expectedRevision)).toEqual(["1", "2"]);
    expect(store.get("conversation-one")?.content).toMatchObject({ text: "successor", attachmentIds: ["new"] });
    expect((await store.flush("conversation-one")).ok).toBe(false);
  });

  it("retains a successor when another window reattaches the original media after a proven clear", async () => {
    const original = draft({ attachmentIds: ["original-media"] });
    const remote = draft({ revision: "3", text: "other window", attachmentIds: ["original-media"] });
    const persist = vi.fn(async (input: DraftInput) => {
      if (input.expectedRevision === "1")
        throw { code: "draft-cleared-by-send", details: { currentRevision: "2" } };
      if (input.expectedRevision === "2") throw { code: "stale-draft" };
      return draft({ ...input, revision: "4" });
    });
    const store = new DraftStore(persist, events, async () => remote);
    store.adopt("conversation-one", original);
    const content = store.get("conversation-one")!.content;
    store.hold("conversation-one");
    store.clearForSend("conversation-one");
    await store.edit("conversation-one", { text: "", attachmentIds: ["new-media"] });
    store.preserveUnconfirmedSend("conversation-one", content);
    store.release("conversation-one");
    await store.flush("conversation-one");
    expect(persist.mock.calls.map(([input]) => input.expectedRevision)).toEqual(["1", "2"]);
    expect(store.get("conversation-one")?.content).toMatchObject({ text: "", attachmentIds: ["new-media"] });
    expect((await store.flush("conversation-one")).ok).toBe(false);
    expect((await store.edit("conversation-one", { text: "further edit" })).ok).toBe(false);
    expect((await store.retry("conversation-one")).ok).toBe(false);
    expect((await store.flushAll()).ok).toBe(false);
    expect(persist).toHaveBeenCalledTimes(2);
    expect(store.discardLocalChanges("conversation-one")).toBe(true);
    expect(store.retainedTexts("conversation-one")).toContain("stored text");
    store.adopt("conversation-one", remote);
    expect(store.get("conversation-one")?.content).toMatchObject({ text: "other window", attachmentIds: ["original-media"] });
    expect(persist).toHaveBeenCalledTimes(2);
  });
});

describe("DraftStore authoritative coordination", () => {
  it.each(["snapshot then event", "event then snapshot"] as const)("preserves an observed rotation across %s", async order => {
    const before = draft({ id: "D1", revision: "7", text: "" });
    const cleared = { ...before, revision: "8" };
    const replacement = draft({ id: "D2", revision: "9", text: "F" });
    const store = new DraftStore(async input => draft(input), events, async () => replacement);
    store.adopt("conversation-one", before);
    const readAt = store.mark();
    if (order === "snapshot then event") {
      store.adopt("conversation-one", replacement, readAt);
      store.applyAuthoritative(cleared);
    } else {
      store.applyAuthoritative(replacement);
      store.applyAuthoritative(cleared, readAt);
    }
    await Promise.resolve();
    expect(store.get("conversation-one")).toMatchObject({ id: "D2", revision: "9", content: { text: "F" } });
    expect(store.retainedTexts("conversation-one")).toEqual([]);
  });

  it("verifies a displaced identity before reversing an observed replacement", async () => {
    const replacement = draft({ id: "D2", revision: "9", text: "F" });
    const load = vi.fn(async () => replacement);
    const store = new DraftStore(async input => draft(input), events, load);
    store.adopt("conversation-one", draft({ id: "D1", revision: "7", text: "" }));
    store.applyAuthoritative(replacement);
    expect(store.get("conversation-one")).toMatchObject({ id: "D2", content: { text: "F" } });
    store.applyAuthoritative(draft({ id: "D1", revision: "8", text: "" }));
    await vi.waitFor(() => expect(load).toHaveBeenCalledTimes(1));
    await Promise.resolve();
    expect(store.get("conversation-one")).toMatchObject({ id: "D2", revision: "9", content: { text: "F" } });
    expect(store.retainedTexts("conversation-one")).toEqual([]);
  });

  it("accepts a verified genuine return to a displaced identity", async () => {
    const restored = draft({ id: "D1", revision: "8", text: "restored" });
    let resolveLoad!: (value: Draft | undefined) => void;
    const store = new DraftStore(async input => draft(input), events, () => new Promise(resolve => { resolveLoad = resolve; }));
    store.adopt("conversation-one", draft({ id: "D1", revision: "7", text: "" }));
    store.applyAuthoritative(draft({ id: "D2", revision: "1", text: "F" }));
    store.applyAuthoritative(restored);
    expect(store.get("conversation-one")?.id).toBe("D2");
    resolveLoad(restored);
    await vi.waitFor(() => expect(store.get("conversation-one")?.id).toBe("D1"));
  });

  it("does not apply a displaced identity verification after a newer event", async () => {
    let resolveLoad!: (value: Draft | undefined) => void;
    const store = new DraftStore(async input => draft(input), events, () => new Promise(resolve => { resolveLoad = resolve; }));
    store.adopt("conversation-one", draft({ id: "D1", revision: "7", text: "" }));
    store.applyAuthoritative(draft({ id: "D2", revision: "1", text: "F" }));
    store.applyAuthoritative(draft({ id: "D1", revision: "8", text: "" }));
    store.applyAuthoritative(draft({ id: "D2", revision: "2", text: "Fo" }));
    resolveLoad(draft({ id: "D1", revision: "8", text: "" }));
    await Promise.resolve();
    expect(store.get("conversation-one")).toMatchObject({ id: "D2", revision: "2", content: { text: "Fo" } });
  });

  it("does not apply a displaced identity verification after a save", async () => {
    let resolveLoad!: (value: Draft | undefined) => void;
    const store = new DraftStore(
      async input => draft({ ...input, revision: "2" }),
      events,
      () => new Promise(resolve => { resolveLoad = resolve; }),
    );
    store.adopt("conversation-one", draft({ id: "D1", revision: "7", text: "" }));
    store.applyAuthoritative(draft({ id: "D2", revision: "1", text: "F" }));
    store.applyAuthoritative(draft({ id: "D1", revision: "8", text: "" }));
    await store.edit("conversation-one", { text: "Fo" });
    resolveLoad(draft({ id: "D1", revision: "8", text: "" }));
    await Promise.resolve();
    expect(store.get("conversation-one")).toMatchObject({ id: "D2", revision: "2", content: { text: "Fo" } });
  });

  it("does not clear a slot moved while buffered identity verification is pending", async () => {
    let resolveLoad!: (value: Draft | undefined) => void;
    const store = new DraftStore(async input => draft(input), events, () => new Promise(resolve => { resolveLoad = resolve; }));
    store.applyAuthoritative(draft({ id: "buffered" }));
    store.adopt("conversation-one", draft({ id: "D1", revision: "1", text: "source" }));
    store.followMerge("conversation-one", "conversation-two");
    resolveLoad(undefined);
    await Promise.resolve();
    expect(store.get("conversation-two")).toMatchObject({ id: "D1", revision: "1", content: { text: "source" } });
  });

  it.each(["absent", "different"] as const)("ignores a deferred %s verification after a first save", async result => {
    let resolveLoad!: (value: Draft | undefined) => void;
    const load = vi.fn(() => new Promise<Draft | undefined>(resolve => { resolveLoad = resolve; }));
    const changed = vi.fn();
    const store = new DraftStore(async input => draft({ ...input, id: "D1", revision: "1" }), { ...events, changed }, load);
    store.applyAuthoritative(draft({ id: "buffered" }));
    store.adopt("conversation-one", undefined);
    expect(load).toHaveBeenCalledTimes(1);
    await store.edit("conversation-one", { text: "F" });
    changed.mockClear();
    resolveLoad(result === "absent" ? undefined : draft({ id: "foreign", revision: "2", text: "old" }));
    await Promise.resolve();
    expect(store.get("conversation-one")).toMatchObject({ id: "D1", revision: "1", content: { text: "F" } });
    expect(changed).not.toHaveBeenCalled();
  });

  it("does not clear a held slot when buffered identity verification finds no draft", async () => {
    let resolveLoad!: (value: Draft | undefined) => void;
    const store = new DraftStore(async input => draft(input), events, () => new Promise(resolve => { resolveLoad = resolve; }));
    store.applyAuthoritative(draft({ id: "buffered" }));
    store.adopt("conversation-one", draft({ id: "D1", revision: "1", text: "sent" }));
    store.hold("conversation-one");
    resolveLoad(undefined);
    await Promise.resolve();
    expect(store.get("conversation-one")).toMatchObject({ id: "D1", revision: "1", held: true, content: { text: "sent" } });
  });

  it("fences a rotated identity against a late unmarked event", async () => {
    const persist = vi.fn(async (input: DraftInput) => draft({ ...input, id: "D2", revision: input.text === "F" ? "9" : "10" }));
    const notice = vi.fn();
    const store = new DraftStore(persist, { ...events, notice });
    const old = draft({ id: "D1", revision: "8", text: "" });
    store.adopt("conversation-one", old);
    await store.edit("conversation-one", { text: "F" });
    store.applyAuthoritative(old);
    expect(store.get("conversation-one")).toMatchObject({ id: "D2", revision: "9", content: { text: "F" } });
    expect(store.retainedTexts("conversation-one")).toEqual([]);
    expect(notice).not.toHaveBeenCalledWith("conversation-one", "remote-update");
    await store.edit("conversation-one", { text: "Fo" });
    expect(persist).toHaveBeenLastCalledWith(expect.objectContaining({ id: "D2", expectedRevision: "9" }));
  });

  it.each(["adopt", "event"] as const)("orders marked %s snapshots against saves", async method => {
    const changed = vi.fn();
    const notice = vi.fn();
    const store = new DraftStore(async input => draft({ ...input, id: "D2", revision: "9" }), { ...events, changed, notice });
    const old = draft({ id: "D1", revision: "8", text: "" });
    store.adopt("conversation-one", old);
    const readAt = store.mark();
    await store.edit("conversation-one", { text: "F" });
    changed.mockClear();
    notice.mockClear();
    const apply = (value: Draft, mark: number) => method === "adopt"
      ? store.adopt("conversation-one", value, mark)
      : store.applyAuthoritative(value, mark);
    apply(old, readAt);
    const foreign = draft({ id: "DX", revision: "12", text: "remote" });
    apply(foreign, readAt);
    expect(store.get("conversation-one")).toMatchObject({ id: "D2", revision: "9", content: { text: "F" } });
    expect(changed).not.toHaveBeenCalled();
    expect(notice).not.toHaveBeenCalled();
    apply(foreign, store.mark());
    expect(store.get("conversation-one")?.id).toBe("DX");
  });

  it("ignores an absent snapshot read before the first save, but accepts a later one", async () => {
    const persist = vi.fn(async (input: DraftInput) => draft({ ...input, id: "D1", revision: input.text === "F" ? "1" : "2" }));
    const changed = vi.fn();
    const store = new DraftStore(persist, { ...events, changed });
    store.adopt("conversation-one", undefined);
    const readAt = store.mark();
    await store.edit("conversation-one", { text: "F" });
    changed.mockClear();
    store.adopt("conversation-one", undefined, readAt);
    expect(changed).not.toHaveBeenCalled();
    expect(store.isHydrated("conversation-one")).toBe(true);
    expect(store.get("conversation-one")).toMatchObject({ id: "D1", revision: "1", content: { text: "F" } });
    await store.edit("conversation-one", { text: "Fo" });
    expect(persist).toHaveBeenLastCalledWith(expect.objectContaining({ id: "D1", expectedRevision: "1" }));
    store.adopt("conversation-one", undefined, store.mark());
    expect(store.get("conversation-one")).toMatchObject({ id: "", revision: "0", content: { text: "" } });
  });

  it.each(["adopt", "event"] as const)("allows newer same-identity marked %s snapshots", async method => {
    const store = new DraftStore(async input => draft({ ...input, revision: "2" }), events);
    store.adopt("conversation-one", draft({ text: "", revision: "1" }));
    const readAt = store.mark();
    await store.edit("conversation-one", { text: "F" });
    const apply = (value: Draft) => method === "adopt"
      ? store.adopt("conversation-one", value, readAt)
      : store.applyAuthoritative(value, readAt);
    apply(draft({ text: "old", revision: "1" }));
    apply(draft({ text: "equal", revision: "2" }));
    expect(store.get("conversation-one")?.content.text).toBe("F");
    apply(draft({ text: "newer", revision: "3" }));
    expect(store.get("conversation-one")).toMatchObject({ revision: "3", content: { text: "newer" } });
  });

  it("fences the old identity after saving a missing draft as new", async () => {
    const persist = vi.fn(async (input: DraftInput) => {
      if (input.id) throw { code: "not-found", message: "missing" };
      return draft({ ...input, id: "D2", revision: "9" });
    });
    const store = new DraftStore(persist, events);
    const old = draft({ id: "D1", revision: "8", text: "" });
    store.adopt("conversation-one", old);
    await store.edit("conversation-one", { text: "F" });
    await store.saveAsNew("conversation-one");
    store.applyAuthoritative(old);
    expect(store.get("conversation-one")).toMatchObject({ id: "D2", revision: "9", content: { text: "F" } });
  });

  it("keeps a recovered caption through delayed persistence, typing, and first native identity assignment", async () => {
    let resolvePersist!: (value: Draft) => void;
    const persist = vi.fn((input: DraftInput) => persist.mock.calls.length === 1
      ? new Promise<Draft>(resolve => { resolvePersist = resolve; })
      : Promise.resolve(draft({ ...input, revision: "2" })));
    const store = new DraftStore(persist, events);
    store.adopt("conversation-one", undefined);

    const recovered = store.recoverRcsContent("conversation-one", "message-one\u0000attachment-zero", {
      caption: "Hello",
      attachmentIds: ["file-one"],
    });
    await vi.waitFor(() => expect(persist).toHaveBeenCalledTimes(1));
    const typed = store.edit("conversation-one", { text: "Hello\nTyped reply" });
    resolvePersist(draft({ id: "assigned-id", text: "Hello", attachmentIds: ["file-one"], revision: "1" }));
    await Promise.all([recovered, typed]);

    await store.recoverRcsContent("conversation-one", "message-one\u0000attachment-zero", {
      caption: "Hello",
      attachmentIds: ["file-one"],
    });

    expect(store.get("conversation-one")?.content).toMatchObject({ text: "Hello\nTyped reply", attachmentIds: ["file-one"] });
  });

  it("keeps a recovered caption after a retained save failure", async () => {
    const store = new DraftStore(async () => { throw { code: "offline", message: "offline" }; }, events);
    store.adopt("conversation-one", draft({ text: "", attachmentIds: [] }));

    await store.recoverRcsContent("conversation-one", "message-one\u0000attachment-zero", { caption: "Hello", attachmentIds: [] });
    await store.recoverRcsContent("conversation-one", "message-one\u0000attachment-zero", { caption: "Hello", attachmentIds: [] });

    expect(store.get("conversation-one")?.content.text).toBe("Hello");
    expect(store.saveState("conversation-one")).toBe("failed");
  });

  it("restores a caption after stale-save reconciliation accepts replacement host content", async () => {
    const replacement = draft({ id: "replacement-id", text: "", attachmentIds: [], revision: "2" });
    const store = new DraftStore(
      async () => { throw { code: "stale-draft", message: "stale" }; },
      events,
      async () => replacement,
    );
    store.adopt("conversation-one", draft({ text: "", attachmentIds: [] }));

    await store.recoverRcsContent("conversation-one", "message-one\u0000attachment-zero", { caption: "Hello", attachmentIds: ["file-one"] });
    await store.recoverRcsContent("conversation-one", "message-one\u0000attachment-zero", { caption: "Hello", attachmentIds: ["file-one"] });

    expect(store.get("conversation-one")).toMatchObject({
      id: "replacement-id",
      content: { text: "Hello", attachmentIds: ["file-one"] },
    });
  });

  it("keeps recovery provenance when a dirty slot ignores an authoritative replacement, then clears it after an accepted clear", async () => {
    let fail = true;
    const store = new DraftStore(async input => {
      if (fail) throw { code: "offline", message: "offline" };
      return draft({ ...input, revision: "3" });
    }, events);
    store.adopt("conversation-one", draft({ text: "", attachmentIds: [] }));

    await store.recoverRcsContent("conversation-one", "message-one\u0000attachment-zero", { caption: "Hello", attachmentIds: ["file-one"] });
    store.applyAuthoritative(draft({ id: "other-id", text: "", attachmentIds: [], revision: "2" }));
    await store.recoverRcsContent("conversation-one", "message-one\u0000attachment-zero", { caption: "Hello", attachmentIds: ["file-one"] });
    expect(store.get("conversation-one")).toMatchObject({ id: "draft-one", content: { text: "Hello", attachmentIds: ["file-one"] } });

    fail = false;
    await store.retry("conversation-one");
    store.applyAuthoritative(draft({ text: "", attachmentIds: [], revision: "4" }));
    await store.recoverRcsContent("conversation-one", "message-one\u0000attachment-zero", { caption: "Hello", attachmentIds: ["file-one"] });
    expect(store.get("conversation-one")?.content.text).toBe("Hello");
  });

  it("re-recovers later eligible files and intentionally removed files without duplicating the caption", async () => {
    const store = new DraftStore(async input => draft({ ...input, revision: "2" }), events);
    store.adopt("conversation-one", draft({ text: "", attachmentIds: [] }));

    await store.recoverRcsContent("conversation-one", "message-one\u0000attachment-zero", { caption: "Hello", attachmentIds: ["file-one"] });
    await store.recoverRcsContent("conversation-one", "message-one\u0000attachment-zero", { caption: "Hello", attachmentIds: ["file-one", "file-two"] });
    await store.edit("conversation-one", { attachmentIds: ["file-two"] });
    await store.recoverRcsContent("conversation-one", "message-one\u0000attachment-zero", { caption: "Hello", attachmentIds: ["file-one", "file-two"] });

    expect(store.get("conversation-one")?.content).toMatchObject({ text: "Hello", attachmentIds: ["file-two", "file-one"] });
  });

  it("invalidates a recovered caption when separate edits leave the draft empty", async () => {
    const store = new DraftStore(async input => draft({ ...input, revision: "2" }), events);
    store.adopt("conversation-one", draft({ text: "", attachmentIds: [] }));

    await store.recoverRcsContent("conversation-one", "message-one\u0000attachment-zero", { caption: "Hello", attachmentIds: ["file-one"] });
    await store.edit("conversation-one", { attachmentIds: [] });
    await store.edit("conversation-one", { text: "" });
    await store.recoverRcsContent("conversation-one", "message-one\u0000attachment-zero", { caption: "Hello", attachmentIds: ["file-one"] });

    expect(store.get("conversation-one")?.content).toMatchObject({ text: "Hello", attachmentIds: ["file-one"] });
  });

  it("drops recovered caption provenance when reset drops the slot", async () => {
    const store = new DraftStore(async input => draft(input), events);
    store.adopt("conversation-one", draft({ text: "", attachmentIds: [] }));
    await store.recoverRcsContent("conversation-one", "message-one\u0000attachment-zero", { caption: "Hello", attachmentIds: [] });
    store.reset();
    store.adopt("conversation-one", draft({ text: "", attachmentIds: [] }));
    await store.recoverRcsContent("conversation-one", "message-one\u0000attachment-zero", { caption: "Hello", attachmentIds: [] });

    expect(store.get("conversation-one")?.content.text).toBe("Hello");
  });

  it("silently adopts a clean same-draft text mirror", () => {
    const notices: [string, string][] = [];
    const store = new DraftStore(async input => draft({ ...input, revision: "2" }), {
      ...events,
      notice: (key, event) => notices.push([key, event]),
    });
    store.adopt("conversation-one", draft({ text: "first", revision: "1" }));

    store.applyAuthoritative(draft({ text: "mirrored", revision: "2" }));

    expect(store.get("conversation-one")?.content.text).toBe("mirrored");
    expect(store.hasUndo("conversation-one")).toBe(false);
    expect(store.retainedText("conversation-one")).toBeUndefined();
    expect(notices).toEqual([]);
  });

  it("does not restore retained text onto different recipients", async () => {
    const remote = draft({ text: "remote", recipientIds: ["+15550002"], revision: "2" });
    const store = new DraftStore(async input => {
      if (input.expectedRevision === "1") throw { code: "stale-draft", message: "stale" };
      return draft({ ...input, revision: "3" });
    }, events, async () => remote);
    store.adopt("conversation-one", draft({ text: "original" }));

    await store.edit("conversation-one", { text: "retained" });

    expect(store.hasUndo("conversation-one")).toBe(false);
    expect(store.retainedText("conversation-one")).toBe("retained");
    await expect(store.undo("conversation-one")).resolves.toEqual({ ok: false, error: "No retained draft text is available." });
  });

  it("returns review-required from flush after structural adoption", async () => {
    const remote = draft({ recipientIds: ["+15550002"], revision: "2" });
    const store = new DraftStore(async () => { throw { code: "stale-draft", message: "stale" }; }, events, async () => remote);
    store.adopt("conversation-one", draft());

    const pending = store.edit("conversation-one", { text: "local" });
    await expect(pending).resolves.toMatchObject({ ok: false, reviewRequired: true });
    await expect(store.flush("conversation-one")).resolves.toMatchObject({ ok: false, reviewRequired: true });
  });

  it("keeps the hydration snapshot when a buffered event has a different identity", () => {
    const store = new DraftStore(async input => draft(input), events);
    store.applyAuthoritative(draft({ id: "old-id", text: "discarded", revision: "9" }));
    store.adopt("conversation-one", draft({ id: "new-id", text: "current", revision: "1" }));

    expect(store.get("conversation-one")).toMatchObject({ id: "new-id", content: { text: "current" } });
  });

  it("uses a verified buffered identity when the hydration snapshot is stale", async () => {
    const current = draft({ id: "current", text: "current host", revision: "2" });
    const store = new DraftStore(async input => draft(input), events, async () => current);
    store.applyAuthoritative(current);
    store.adopt("conversation-one", draft({ id: "stale", text: "stale snapshot", revision: "9" }));

    await vi.waitFor(() => expect(store.get("conversation-one")).toMatchObject({ id: "current", content: { text: "current host" } }));
  });

  it("clears an unverified hydration identity so its delayed event cannot resurrect it", async () => {
    const store = new DraftStore(async input => draft(input), events, async () => undefined);
    store.applyAuthoritative(draft({ id: "old", text: "old event", revision: "2" }));
    store.adopt("conversation-one", draft({ id: "snapshot", text: "snapshot", revision: "1" }));

    await vi.waitFor(() => expect(store.get("conversation-one")).toMatchObject({ id: "", content: { text: "" } }));
    store.applyAuthoritative(draft({ id: "snapshot", text: "resurrected", revision: "1" }));
    expect(store.get("conversation-one")?.content.text).toBe("");
  });

  it("releases a failed sent-revision verification so retry can verify again", async () => {
    let attempts = 0;
    const host = draft({ text: "", revision: "2" });
    const store = new DraftStore(async input => draft(input), events, async () => {
      attempts += 1;
      if (attempts === 1) throw { code: "offline", message: "offline" };
      return host;
    });
    store.adopt("conversation-one", draft({ text: "sent" }));

    store.markSent("conversation-one", 0);
    await vi.waitFor(() => expect(store.saveState("conversation-one")).toBe("failed"));
    await expect(store.retry("conversation-one")).resolves.toEqual({ ok: true });
    expect(store.get("conversation-one")?.held).toBe(false);
  });

  it("keeps complete local content and fails conservatively when the host row is absent after a stale save", async () => {
    const writes: DraftInput[] = [];
    const store = new DraftStore(async input => {
      writes.push(input);
      throw { code: "stale-draft", message: "stale" };
    }, events, async () => undefined);
    store.adopt("conversation-one", draft({ text: "stored", gatewayId: "gateway", simId: "sim-stored", attachmentIds: ["stored-file"] }));

    await expect(store.edit("conversation-one", { text: "local", gatewayId: "gateway", simId: "sim-local", attachmentIds: ["local-file"] }))
      .resolves.toEqual({ ok: false, error: "Draft no longer exists." });

    expect(writes).toHaveLength(1);
    expect(store.saveState("conversation-one")).toBe("failed");
    expect(store.get("conversation-one")).toMatchObject({
      id: "draft-one",
      conversationId: "conversation-one",
      content: { text: "local", recipientIds: ["+15550001"], gatewayId: "gateway", simId: "sim-local", attachmentIds: ["local-file"] },
      error: { code: "not-found" },
    });
  });

  it("recreates a deleted draft only on explicit recovery with its complete local content", async () => {
    const writes: DraftInput[] = [];
    let missing = true;
    const store = new DraftStore(async input => {
      writes.push(input);
      if (missing) throw { code: "not-found", message: "deleted" };
      return draft({ ...input, id: "replacement", conversationId: "conversation-recovered", revision: "1" });
    }, events);
    store.adopt("conversation-one", draft({ gatewayId: "gateway", simId: "sim", attachmentIds: ["file"] }));

    await expect(store.edit("conversation-one", { text: "kept", recipientIds: ["+15550002"] })).resolves.toMatchObject({ ok: false });
    expect(writes).toHaveLength(1);
    await expect(store.flush("conversation-one")).resolves.toMatchObject({ ok: false });

    missing = false;
    await expect(store.saveAsNew("conversation-one")).resolves.toEqual({ ok: true });
    expect(writes.at(-1)).toMatchObject({ id: "", conversationId: "conversation-one", expectedRevision: "0", text: "kept", recipientIds: ["+15550002"], attachmentIds: ["file"], gatewayId: "gateway", simId: "sim" });
    expect(store.get("conversation-one")).toMatchObject({ id: "replacement", conversationId: "conversation-recovered", revision: "1", error: undefined });
    await expect(store.flush("conversation-one")).resolves.toEqual({ ok: true });
  });

  it("falls back to a blank conversation only when the original conversation no longer exists", async () => {
    const writes: DraftInput[] = [];
    const store = new DraftStore(async input => {
      writes.push(input);
      if (!input.id) {
        if (input.conversationId) throw { code: "not-found", message: "no history" };
        return draft({ ...input, id: "replacement", conversationId: "conversation-new", revision: "1" });
      }
      throw { code: "not-found", message: "deleted" };
    }, events);
    store.adopt("conversation-one", draft());
    await store.edit("conversation-one", { text: "kept" });

    await expect(store.saveAsNew("conversation-one")).resolves.toEqual({ ok: true });
    expect(writes.slice(-2)).toEqual([
      expect.objectContaining({ id: "", conversationId: "conversation-one", expectedRevision: "0" }),
      expect.objectContaining({ id: "", conversationId: "", expectedRevision: "0" }),
    ]);
    expect(store.get("conversation-one")).toMatchObject({ conversationId: "conversation-new", id: "replacement" });
  });

  it("keeps deleted-draft recovery actionable after a failed create and coalesces double clicks", async () => {
    let resolveCreate!: (value: Draft) => void;
    const persist = vi.fn(async (input: DraftInput) => {
      if (input.id) throw { code: "not-found", message: "deleted" };
      return new Promise<Draft>(resolve => { resolveCreate = resolve; });
    });
    const store = new DraftStore(persist, events);
    store.adopt("conversation-one", draft());
    await store.edit("conversation-one", { text: "kept" });

    const first = store.saveAsNew("conversation-one");
    const second = store.saveAsNew("conversation-one");
    expect(first).toBe(second);
    await vi.waitFor(() => expect(resolveCreate).toBeTypeOf("function"));
    resolveCreate(draft({ id: "replacement", text: "kept", revision: "2" }));
    await expect(first).resolves.toEqual({ ok: true });
    expect(persist).toHaveBeenCalledTimes(2);
  });

  it("retains complete content and allows another explicit recovery attempt after creation fails", async () => {
    let recoverAttempts = 0;
    const store = new DraftStore(async input => {
      if (input.id) throw { code: "not-found", message: "deleted" };
      recoverAttempts += 1;
      if (recoverAttempts === 1) throw { code: "io", message: "offline" };
      return draft({ ...input, id: "replacement", revision: "2" });
    }, events);
    store.adopt("conversation-one", draft({ attachmentIds: ["file"], gatewayId: "gateway", simId: "sim" }));
    await store.edit("conversation-one", { text: "kept" });

    await expect(store.saveAsNew("conversation-one")).resolves.toEqual({ ok: false, error: "offline" });
    expect(store.get("conversation-one")).toMatchObject({ error: { code: "not-found" }, content: { text: "kept", attachmentIds: ["file"], gatewayId: "gateway", simId: "sim" } });
    await expect(store.saveAsNew("conversation-one")).resolves.toEqual({ ok: true });
  });

  it("saves edits made during deleted-draft recovery against the new identity", async () => {
    let resolveCreate!: (value: Draft) => void;
    const writes: DraftInput[] = [];
    let durable = draft({ text: "old" });
    const store = new DraftStore(async input => {
      writes.push(input);
      if (input.id === "draft-one") throw { code: "not-found", message: "deleted" };
      if (!resolveCreate) return new Promise(resolve => { resolveCreate = resolve; });
      if (input.id === "") return new Promise(resolve => { resolveCreate = resolve; });
      expect(input).toMatchObject({ id: "replacement", expectedRevision: durable.revision });
      durable = draft({ ...durable, ...input, revision: "3" });
      return durable;
    }, events);
    store.adopt("conversation-one", draft({ text: "old" }));
    await store.edit("conversation-one", { text: "first" });

    const recovery = store.saveAsNew("conversation-one");
    await vi.waitFor(() => expect(resolveCreate).toBeTypeOf("function"));
    await store.edit("conversation-one", { text: "during recovery", attachmentIds: ["new-file"] });
    durable = draft({ id: "replacement", text: "first", revision: "2" });
    resolveCreate(durable);
    await expect(recovery).resolves.toEqual({ ok: true });
    await vi.waitFor(() => expect(writes.at(-1)).toMatchObject({ id: "replacement", expectedRevision: "2", text: "during recovery", attachmentIds: ["new-file"] }));
    await expect(store.flush("conversation-one")).resolves.toEqual({ ok: true });
    expect(durable).toMatchObject({ id: "replacement", revision: "3", text: "during recovery", attachmentIds: ["new-file"] });
  });

  it("ignores a deleted-draft recovery completion after session reset", async () => {
    let resolveCreate!: (value: Draft) => void;
    const store = new DraftStore(async input => {
      if (input.id) throw { code: "not-found", message: "deleted" };
      return new Promise(resolve => { resolveCreate = resolve; });
    }, events);
    store.adopt("conversation-one", draft());
    await store.edit("conversation-one", { text: "kept" });
    const recovery = store.saveAsNew("conversation-one");
    await vi.waitFor(() => expect(resolveCreate).toBeTypeOf("function"));
    store.reset();
    resolveCreate(draft({ id: "replacement", text: "kept", revision: "2" }));

    await expect(recovery).resolves.toEqual({ ok: true });
    expect(store.get("conversation-one")).toBeUndefined();
  });

  it("keeps local content blocked when blank recovery finds an occupied host draft", async () => {
    const occupied = draft({ id: "occupied", text: "other window", attachmentIds: ["other-file"], revision: "4" });
    const store = new DraftStore(async input => {
      if (input.id) throw { code: "not-found", message: "deleted" };
      throw { code: "draft-moved", message: "occupied" };
    }, events);
    store.adopt("conversation-one", draft({ text: "stored" }));
    await store.edit("conversation-one", { text: "local", attachmentIds: ["local-file"] });

    await expect(store.saveAsNew("conversation-one")).resolves.toEqual({ ok: false, error: "occupied" });
    expect(occupied).toMatchObject({ text: "other window", attachmentIds: ["other-file"] });
    expect(store.get("conversation-one")).toMatchObject({ content: { text: "local", attachmentIds: ["local-file"] }, error: { code: "not-found" } });
    await expect(store.flush("conversation-one")).resolves.toMatchObject({ ok: false });
  });

  it("discards only the failed local slot without a host write", async () => {
    const persist = vi.fn(async () => { throw { code: "not-found", message: "deleted" }; });
    const store = new DraftStore(persist, events);
    store.adopt("conversation-one", draft());
    await store.edit("conversation-one", { text: "local", attachmentIds: ["file"] });

    expect(store.discardLocalChanges("conversation-one")).toBe(true);
    expect(store.get("conversation-one")).toBeUndefined();
    expect(persist).toHaveBeenCalledTimes(1);
  });

  it("allows a discarded local failure to hydrate and save again in the same conversation", async () => {
    const store = new DraftStore(async input => {
      if (input.id === "draft-one") throw { code: "not-found", message: "deleted" };
      return draft({ ...input, id: "replacement", revision: "2" });
    }, events);
    store.adopt("conversation-one", draft());
    await store.edit("conversation-one", { text: "local" });
    expect(store.discardLocalChanges("conversation-one")).toBe(true);

    store.adopt("conversation-one", undefined);
    await expect(store.edit("conversation-one", { text: "fresh" })).resolves.toEqual({ ok: true });
    expect(store.get("conversation-one")).toMatchObject({ content: { text: "fresh" }, id: "replacement" });
  });

  it("moves retained text to the destination key after a verified draft move", async () => {
    const destination = draft({ id: "destination-draft", conversationId: "conversation-two", text: "remote", revision: "2" });
    const store = new DraftStore(async () => {
      throw { code: "draft-moved", message: "moved", details: { conversationId: "conversation-two" } };
    }, events, async () => destination);
    store.adopt("conversation-one", draft({ text: "local" }));

    await expect(store.edit("conversation-one", { text: "local changed" })).resolves.toMatchObject({ ok: false, reviewRequired: true });
    expect(store.retainedText("conversation-two")).toBe("local changed");
  });

  it("keeps a dirty destination and exposes moved text there without recovery cards", async () => {
    const destination = draft({ id: "destination-draft", conversationId: "conversation-two", text: "remote", revision: "2" });
    const store = new DraftStore(async input => {
      if (input.conversationId === "conversation-one")
        throw { code: "draft-moved", message: "moved", details: { conversationId: "conversation-two" } };
      return draft(input);
    }, events, async () => destination);
    store.adopt("conversation-two", draft({ conversationId: "conversation-two", id: "existing", text: "destination" }));
    store.hold("conversation-two");
    await store.edit("conversation-two", { text: "destination dirty" });
    store.adopt("conversation-one", draft({ text: "source" }));

    await expect(store.edit("conversation-one", { text: "source dirty" })).resolves.toMatchObject({ ok: false, reviewRequired: true });
    expect(store.get("conversation-two")?.content.text).toBe("destination dirty");
    expect(store.retainedText("conversation-two")).toBe("source dirty");
  });

  it("fast-forwards a stale save when the loaded host draft still matches the acknowledged content", async () => {
    let stored = draft({ text: "original", revision: "2" });
    const persist = vi.fn(async (input: DraftInput) => {
      if (input.expectedRevision !== stored.revision) throw { code: "stale-draft", message: "stale" };
      stored = draft({ ...input, revision: "3" });
      return stored;
    });
    const store = new DraftStore(persist, events, async () => stored);
    store.adopt("conversation-one", draft({ text: "original", revision: "1" }));

    await expect(store.edit("conversation-one", { text: "local edit" })).resolves.toEqual({ ok: true });

    expect(persist).toHaveBeenLastCalledWith(expect.objectContaining({ expectedRevision: "2", text: "local edit" }));
    expect(store.get("conversation-one")).toMatchObject({ revision: "3", content: { text: "local edit" } });
  });

  it("adopts structural remote changes after a stale save and makes the local version safely undoable", async () => {
    const remote = draft({ text: "remote", recipientIds: ["+15550002"], attachmentIds: ["remote-file"], revision: "2" });
    const persist = vi.fn(async (input: DraftInput) => {
      if (input.expectedRevision === "1") throw { code: "stale-draft", message: "stale" };
      return draft({ ...input, revision: "3" });
    });
    const store = new DraftStore(persist, events, async () => remote);
    store.adopt("conversation-one", draft({ text: "original", revision: "1" }));

    await expect(store.edit("conversation-one", { text: "local" })).resolves.toMatchObject({ ok: false, reviewRequired: true });
    expect(store.get("conversation-one")).toMatchObject({ content: { text: "remote", recipientIds: ["+15550002"], attachmentIds: ["remote-file"] }, revision: "2" });

    await expect(store.undo("conversation-one")).resolves.toEqual({ ok: false, error: "No retained draft text is available." });
    expect(store.retainedText("conversation-one")).toBe("local");
  });

  it("keeps a sent identity and returned revision while preserving recipients and route", () => {
    const store = new DraftStore(async input => draft(input), events);
    store.adopt("conversation-one", draft({ text: "send me", attachmentIds: ["file"], gatewayId: "gateway", simId: "sim" }));

    store.markSent("conversation-one", 0, "9");

    expect(store.get("conversation-one")).toMatchObject({
      id: "draft-one",
      revision: "9",
      content: { text: "", attachmentIds: [], recipientIds: ["+15550001"], gatewayId: "gateway", simId: "sim" },
    });
  });

  it("saves post-send text with the returned revision instead of resending the sent body", async () => {
    const inputs: DraftInput[] = [];
    const store = new DraftStore(async input => {
      inputs.push(input);
      return draft({ ...input, revision: "10" });
    }, events);
    store.adopt("conversation-one", draft({ text: "sent body", attachmentIds: ["sent-file"], revision: "8" }));
    store.hold("conversation-one");
    await store.edit("conversation-one", { text: "sent body plus typing", attachmentIds: ["sent-file", "new-file"] });

    store.markSent("conversation-one", 0, "9", { text: "new typing", attachmentIds: ["new-file"] });
    await vi.waitFor(() => expect(inputs).toHaveLength(1));

    expect(inputs[0]).toMatchObject({ expectedRevision: "9", text: "new typing", attachmentIds: ["new-file"] });
  });

  it("reconciles an authoritative event received before hydration", () => {
    const store = new DraftStore(async input => draft(input), events);
    store.applyAuthoritative(draft({ text: "event", revision: "3" }));
    store.adopt("conversation-one", draft({ text: "snapshot", revision: "2" }));

    expect(store.get("conversation-one")).toMatchObject({ content: { text: "event" }, revision: "3" });
    expect(store.isHydrated("conversation-one")).toBe(true);
  });

  it("fails pre-hydration saves without persisting, then releases safe local edits", async () => {
    const persisted: DraftInput[] = [];
    const store = new DraftStore(async input => {
      persisted.push(input);
      return draft({ ...input, revision: "8" });
    }, events);

    const saving = store.edit("conversation-one", { text: "local text" });
    await expect(saving).resolves.toEqual({ ok: false, error: "Draft is still loading. Retry once it is available." });
    expect(persisted).toEqual([]);

    store.adopt("conversation-one", draft({ text: "", recipientIds: [], revision: "7" }));
    await vi.waitFor(() => expect(persisted).toHaveLength(1));
    expect(persisted).toMatchObject([{ id: "draft-one", expectedRevision: "7", text: "local text" }]);
  });

  it("keeps both versions when first hydration finds a competing nonempty draft", async () => {
    const persisted = vi.fn(async (input: DraftInput) => draft(input));
    const store = new DraftStore(persisted, events);

    await store.edit("conversation-one", { text: "local", gatewayId: "phone", simId: "sim-a", attachmentIds: ["local-file"] });
    store.adopt("conversation-one", draft({ text: "stored", gatewayId: "phone", simId: "sim-b", attachmentIds: ["stored-file"] }));

    expect(persisted).not.toHaveBeenCalled();
    expect(store.get("conversation-one")).toMatchObject({ content: { text: "local", attachmentIds: ["local-file"] }, error: { code: "stale-draft" } });
    expect(store.retainedText("conversation-one")).toBe("stored");
  });

  it("records empty hydration so an empty existing conversation can save", async () => {
    const persisted = vi.fn(async (input: DraftInput) => draft({ ...input, id: "draft-created", revision: "1" }));
    const store = new DraftStore(persisted, events);

    store.adopt("conversation-one", undefined);
    await expect(store.edit("conversation-one", { text: "first reply" })).resolves.toEqual({ ok: true });

    expect(persisted).toHaveBeenCalledWith(expect.objectContaining({ conversationId: "conversation-one", id: "", expectedRevision: "0" }));
  });

  it("does not let an older authoritative event replace a newer revision", () => {
    const store = new DraftStore(async input => draft(input), events);

    store.adopt("conversation-one", draft({ text: "revision one", revision: "1" }));
    store.applyAuthoritative(draft({ text: "revision maximum minus one", revision: "18446744073709551614" }));
    store.applyAuthoritative(draft({ text: "revision maximum", revision: "18446744073709551615" }));
    store.applyAuthoritative(draft({ text: "stale", revision: "18446744073709551614" }));

    expect(store.get("conversation-one")).toMatchObject({ content: { text: "revision maximum" }, revision: "18446744073709551615" });
  });

  it("coordinates two stores through CAS without crossing conversations", async () => {
    const stored = new Map<string, Draft>([
      ["conversation-one", draft()],
      ["conversation-two", draft({ id: "draft-two", conversationId: "conversation-two", text: "two" })],
    ]);
    const persist = async (input: DraftInput) => {
      const current = stored.get(input.conversationId);
      if (current && input.expectedRevision !== current.revision)
        throw { code: "stale-draft", message: "stale" };
      const saved = draft({ ...input, id: current?.id ?? "draft-created", revision: (BigInt(current?.revision ?? "0") + 1n).toString() });
      stored.set(saved.conversationId, saved);
      return saved;
    };
    const first = new DraftStore(persist, events);
    const second = new DraftStore(persist, events, async conversationId => stored.get(conversationId));
    first.adopt("conversation-one", stored.get("conversation-one"));
    second.adopt("conversation-one", stored.get("conversation-one"));
    second.adopt("conversation-two", stored.get("conversation-two"));

    await first.edit("conversation-one", { text: "first" });
    second.applyAuthoritative(stored.get("conversation-one")!);
    await expect(second.edit("conversation-one", { text: "second" })).resolves.toEqual({ ok: true });
    await expect(second.edit("conversation-two", { text: "other" })).resolves.toEqual({ ok: true });
    expect(stored.get("conversation-one")?.text).toBe("second");
    expect(stored.get("conversation-two")?.text).toBe("other");
  });

  it("keeps a dirty second writer unchanged when shared CAS rejects its stale revision", async () => {
    let stored = draft({ text: "original", revision: "1" });
    const persist = async (input: DraftInput) => {
      if (input.expectedRevision !== stored.revision) throw { code: "stale-draft", message: "stale" };
      stored = draft({ ...input, revision: (BigInt(stored.revision) + 1n).toString() });
      return stored;
    };
    const first = new DraftStore(persist, events);
    const second = new DraftStore(persist, events, async () => stored);
    first.adopt("conversation-one", stored);
    second.adopt("conversation-one", stored);

    await first.edit("conversation-one", { text: "first writer" });
    await expect(second.edit("conversation-one", { text: "second writer" })).resolves.toEqual({ ok: true });
    expect(second.get("conversation-one")).toMatchObject({ content: { text: "second writer" }, error: undefined });
    expect(stored.text).toBe("second writer");
  });

  it("does not overwrite a dirty receiver with another window's event", async () => {
    const store = new DraftStore(async input => draft(input), events);
    store.adopt("conversation-one", draft());
    const saving = store.edit("conversation-one", { text: "local edit" });
    store.applyAuthoritative(draft({ text: "remote edit", revision: "2" }));

    expect(store.get("conversation-one")?.content.text).toBe("local edit");
    await saving;
  });

  it("does not restore an old undo after later local edits and host updates", async () => {
    let host = draft({ text: "A", revision: "1" });
    const writes: DraftInput[] = [];
    const store = new DraftStore(async input => {
      writes.push(input);
      if (input.expectedRevision !== host.revision) throw { code: "stale-draft", message: "stale" };
      host = draft({ ...input, revision: (BigInt(host.revision) + 1n).toString() });
      return host;
    }, events, async () => host);
    store.adopt("conversation-one", host);
    store.applyAuthoritative(draft({ text: "B", revision: "2" }));

    await store.edit("conversation-one", { text: "C" });
    host = draft({ text: "D", revision: "4" });
    store.applyAuthoritative(host);
    await store.edit("conversation-one", { text: "E" });

    await expect(store.undo("conversation-one")).resolves.toEqual({ ok: false, error: "No retained draft text is available." });
    expect(store.get("conversation-one")?.content.text).toBe("E");
    expect(writes.map(write => write.text)).not.toContain("A");
  });

  it("acknowledges an in-flight held save before the next CAS edit", async () => {
    let resolveFirst: ((value: Draft) => void) | undefined;
    let stored = draft({ revision: "1" });
    const store = new DraftStore(async input => {
      if (!resolveFirst) return new Promise<Draft>(resolve => { resolveFirst = resolve; });
      if (input.expectedRevision !== stored.revision) throw { code: "stale-draft", message: "stale" };
      stored = draft({ ...input, revision: "3" });
      return stored;
    }, events);
    store.adopt("conversation-one", stored);

    const saving = store.edit("conversation-one", { text: "first" });
    await vi.waitFor(() => expect(resolveFirst).toBeTypeOf("function"));
    store.hold("conversation-one");
    stored = draft({ text: "first", revision: "2" });
    resolveFirst!(stored);
    await expect(saving).resolves.toEqual({ ok: false, error: "A send is in progress; your edits are kept and saved afterwards." });
    store.release("conversation-one");
    await expect(store.edit("conversation-one", { text: "second" })).resolves.toEqual({ ok: true });
  });

  it("does not resurrect a sent draft from a delayed authoritative payload", () => {
    const store = new DraftStore(async input => draft(input), events);
    const saved = draft({ text: "sent text", revision: "9" });
    store.adopt("conversation-one", saved);
    store.markSent("conversation-one", 0, "10");
    store.applyAuthoritative(saved);

    expect(store.get("conversation-one")?.content).toMatchObject({ text: "", recipientIds: ["+15550001"], attachmentIds: [] });
  });

  it("fences only delayed sent revisions while accepting newer same-id snapshots", () => {
    const store = new DraftStore(async input => draft(input), events);
    const sent = draft({ text: "sent text", revision: "9" });
    store.adopt("conversation-one", sent);
    store.markSent("conversation-one", 0, "10");
    store.adopt("conversation-one", sent);
    expect(store.get("conversation-one")?.content.text).toBe("");

    store.adopt("conversation-one", draft({ text: "new text", revision: "10" }));
    store.applyAuthoritative(draft({ text: "newer text", revision: "11" }));
    expect(store.get("conversation-one")).toMatchObject({ content: { text: "newer text" }, revision: "11" });
  });

  it("accepts a newer moved payload but rejects equal and older source payloads", async () => {
    const store = new DraftStore(async input => draft({ ...input, id: "moved-draft", conversationId: "destination", revision: "2" }), events);
    store.adopt("destination", undefined);
    await store.edit("destination", { text: "destination edit" });

    store.adopt("source", draft({ conversationId: "source", id: "source-draft", text: "" }));
    await expect(store.edit("source", { text: "source edit" })).resolves.toMatchObject({ ok: false, reviewRequired: true });
    expect(store.get("destination")?.content.text).toBe("source edit");

    store.applyAuthoritative(draft({ id: "moved-draft", conversationId: "destination", text: "authoritative destination", revision: "3" }));
    expect(store.get("destination")?.content.text).toBe("authoritative destination");
    store.applyAuthoritative(draft({ id: "moved-draft", conversationId: "destination", text: "stale source", revision: "2" }));
    expect(store.get("destination")?.content.text).toBe("authoritative destination");
  });

  it("installs and hydrates a newly created draft before later edits flush", async () => {
    const saved: DraftInput[] = [];
    const store = new DraftStore(async input => {
      saved.push(input);
      return draft({ ...input, id: "created", conversationId: "conversation-created", revision: String(saved.length) });
    }, events);

    const { key, saved: created } = store.createNew("+15550001");
    await expect(created).resolves.toEqual({ ok: true });
    await expect(store.edit(key, { text: "after creation" })).resolves.toEqual({ ok: true });
    await expect(store.flush(key)).resolves.toEqual({ ok: true });

    expect(store.isHydrated(key)).toBe(true);
    expect(saved.at(-1)).toMatchObject({ conversationId: "conversation-created", id: "created", text: "after creation" });
  });

  it("keeps retained copy text after later edits clear undo", async () => {
    const remote = draft({ text: "remote", recipientIds: ["+15550002"], revision: "2" });
    const store = new DraftStore(async () => { throw { code: "stale-draft", message: "stale" }; }, events, async () => remote);
    store.adopt("conversation-one", draft({ text: "original" }));

    await store.edit("conversation-one", { text: "unique local copy" });
    await store.edit("conversation-one", { text: "later edit" });

    expect(store.retainedText("conversation-one")).toBe("unique local copy");
  });

  it("does not mutate the moved source identity when a dirty destination collides", async () => {
    const destination = draft({ id: "destination", conversationId: "conversation-two", text: "host", revision: "2" });
    const store = new DraftStore(async input => {
      if (input.conversationId === "conversation-one") throw { code: "draft-moved", details: { conversationId: "conversation-two" }, message: "moved" };
      return draft(input);
    }, events, async () => destination);
    store.adopt("conversation-two", draft({ id: "destination", conversationId: "conversation-two", text: "destination" }));
    store.hold("conversation-two");
    await store.edit("conversation-two", { text: "unsaved destination" });
    store.adopt("conversation-one", draft({ text: "source" }));

    await expect(store.edit("conversation-one", { text: "source unsaved" })).resolves.toMatchObject({ reviewRequired: true });
    expect(store.get("conversation-one")).toMatchObject({ conversationId: "conversation-one", id: "draft-one" });
    expect(store.get("conversation-two")?.content.text).toBe("unsaved destination");
  });

  it("clears sent content before missing-revision verification and never resends it after failure", async () => {
    let loads = 0;
    const writes: DraftInput[] = [];
    const store = new DraftStore(async input => {
      writes.push(input);
      return draft({ ...input, revision: "3" });
    }, events, async () => {
      loads += 1;
      if (loads === 1) throw { message: "offline" };
      return draft({ text: "", attachmentIds: [], revision: "2" });
    });
    store.adopt("conversation-one", draft({ text: "sent prefix", attachmentIds: ["sent-file"] }));

    store.markSent("conversation-one", 0);
    await vi.waitFor(() => expect(store.saveState("conversation-one")).toBe("failed"));
    expect(store.get("conversation-one")?.content).toMatchObject({ text: "", attachmentIds: [] });
    await store.edit("conversation-one", { text: "new text", attachmentIds: ["new-file"] });
    await expect(store.retry("conversation-one")).resolves.toEqual({ ok: true });

    expect(writes).toEqual([expect.objectContaining({ text: "new text", attachmentIds: ["new-file"] })]);
  });

  it("settles missing sent verification without retrying a deleted host row", async () => {
    const persist = vi.fn(async (input: DraftInput) => draft(input));
    const store = new DraftStore(persist, events, async () => undefined);
    store.adopt("conversation-one", draft({ text: "sent" }));

    store.markSent("conversation-one", 0, undefined, { text: "next" });
    await vi.waitFor(() => expect(store.saveState("conversation-one")).toBe("failed"));
    await expect(store.edit("conversation-one", { text: "later" })).resolves.toMatchObject({ ok: false });
    await expect(store.retry("conversation-one")).resolves.toMatchObject({ ok: false });
    await expect(store.flush("conversation-one")).resolves.toMatchObject({ ok: false });

    expect(store.get("conversation-one")).toMatchObject({ held: false, content: { text: "later" } });
    expect(store.retainedText("conversation-one")).toContain("next");
    expect(persist).not.toHaveBeenCalled();
  });

  it("adopts a different verified sent row for review and retains next-message text", async () => {
    const persist = vi.fn(async (input: DraftInput) => draft(input));
    const replacement = draft({ id: "replacement", text: "host", revision: "3" });
    const store = new DraftStore(persist, events, async () => replacement);
    store.adopt("conversation-one", draft({ text: "sent" }));

    store.markSent("conversation-one", 0, undefined, { text: "next" });
    await vi.waitFor(() => expect(store.get("conversation-one")?.id).toBe("replacement"));

    expect(store.get("conversation-one")).toMatchObject({ held: false, content: { text: "host" } });
    expect(store.retainedText("conversation-one")).toBe("next");
    await expect(store.flush("conversation-one")).resolves.toMatchObject({ ok: false, reviewRequired: true });
    expect(persist).not.toHaveBeenCalled();
  });

  it("skips held slots only when requested and still reports other failures", async () => {
    const store = new DraftStore(async input => {
      if (input.conversationId === "conversation-two") throw { message: "disk full", code: "io" };
      return draft(input);
    }, events);
    store.adopt("conversation-one", draft());
    store.hold("conversation-one");
    void store.edit("conversation-one", { text: "held edit" });
    await expect(store.flushAll({ skipHeld: true })).resolves.toEqual({ ok: true });
    await expect(store.flushAll()).resolves.toMatchObject({ ok: false, key: "conversation-one" });
    store.adopt("conversation-two", draft({ id: "two", conversationId: "conversation-two" }));
    void store.edit("conversation-two", { text: "failing" });
    await expect(store.flushAll({ skipHeld: true })).resolves.toEqual({ ok: false, error: "disk full", key: "conversation-two" });
  });

  it("returns a real save failure from flushAll after an earlier review requirement", async () => {
    const remote = draft({ recipientIds: ["+15550002"], revision: "2" });
    const store = new DraftStore(async input => {
      if (input.conversationId === "conversation-two") throw { message: "disk full", code: "io" };
      throw { code: "stale-draft", message: "stale" };
    }, events, async () => remote);
    store.adopt("conversation-one", draft());
    store.adopt("conversation-two", draft({ id: "two", conversationId: "conversation-two" }));
    void store.edit("conversation-one", { text: "review" });
    void store.edit("conversation-two", { text: "failure" });

    await expect(store.flushAll()).resolves.toEqual({ ok: false, error: "disk full", key: "conversation-two" });
  });

  it("attributes a flushAll failure to the offscreen draft key that failed", async () => {
    const store = new DraftStore(async input => {
      if (input.conversationId === "conversation-two") throw { message: "disk full", code: "io" };
      return draft(input);
    }, events);
    store.adopt("conversation-one", draft({ id: "one", conversationId: "conversation-one", text: "" }));
    store.adopt("conversation-two", draft({ id: "two", conversationId: "conversation-two", text: "" }));
    await expect(store.edit("conversation-one", { text: "saved" })).resolves.toEqual({ ok: true });
    void store.edit("conversation-two", { text: "failing" });

    await expect(store.flushAll()).resolves.toEqual({ ok: false, error: "disk full", key: "conversation-two" });
  });

  it("reports a real disk failure from a dirty destination collision ahead of review", async () => {
    const destination = draft({ id: "destination", conversationId: "conversation-two", text: "host", revision: "2" });
    const store = new DraftStore(async input => {
      if (input.conversationId === "conversation-one")
        throw { code: "draft-moved", details: { conversationId: "conversation-two" }, message: "moved" };
      if (input.text === "disk fail") throw { code: "io", message: "disk full" };
      return draft(input);
    }, events, async () => destination);
    store.adopt("conversation-two", draft({ id: "destination", conversationId: "conversation-two", text: "destination" }));
    await expect(store.edit("conversation-two", { text: "disk fail" })).resolves.toEqual({ ok: false, error: "disk full" });
    store.adopt("conversation-one", draft({ text: "source" }));
    await expect(store.edit("conversation-one", { text: "source unsaved" })).resolves.toMatchObject({ reviewRequired: true });

    await expect(store.flush("conversation-two")).resolves.toEqual({ ok: false, error: "disk full" });
    await expect(store.flushAll()).resolves.toEqual({ ok: false, error: "disk full", key: "conversation-two" });
  });

  it("blocks flushAll with a non-review failure for a dirty first-hydration conflict and still attempts every slot", async () => {
    const writes: string[] = [];
    const store = new DraftStore(async input => {
      writes.push(input.conversationId);
      if (input.conversationId === "conversation-two" && input.text === "disk fail") throw { code: "io", message: "disk full" };
      return draft(input);
    }, events);
    await store.edit("conversation-one", { text: "local first", attachmentIds: ["local"] });
    store.adopt("conversation-two", draft({ id: "two", conversationId: "conversation-two", text: "two" }));
    await expect(store.edit("conversation-two", { text: "disk fail" })).resolves.toEqual({ ok: false, error: "disk full" });
    store.adopt("conversation-one", draft({ text: "stored first", attachmentIds: ["stored"] }));
    writes.length = 0;

    await expect(store.flush("conversation-one")).resolves.toEqual({
      ok: false,
      error: "A stored draft conflicts with local edits. Review both versions before saving.",
    });
    await expect(store.flushAll()).resolves.toEqual({
      ok: false,
      error: "A stored draft conflicts with local edits. Review both versions before saving.",
      key: "conversation-one",
    });
    expect(writes).toEqual(["conversation-two"]);
  });

  it("creates without a moved notice when the host normalizes the entered recipient", async () => {
    const notices: string[] = [];
    const store = new DraftStore(async input => draft({
      ...input,
      id: "created",
      conversationId: "conversation-created",
      recipientIds: ["+18015551234"],
      revision: "1",
    }), { ...events, notice: (_, event) => notices.push(event) });

    const { key, saved } = store.createNew("(801) 555-1234");
    await expect(saved).resolves.toEqual({ ok: true });

    expect(notices).not.toContain("moved");
    expect(store.isHydrated(key)).toBe(true);
    expect(store.get(key)).toMatchObject({ conversationId: "conversation-created", id: "created", revision: "1" });
    expect(store.hasUndo(key)).toBe(false);
  });

  it("allows a reviewed draft to flush after acknowledgement without another edit", async () => {
    const remote = draft({ recipientIds: ["+15550002"], revision: "2" });
    const store = new DraftStore(async () => { throw { code: "stale-draft", message: "stale" }; }, events, async () => remote);
    store.adopt("conversation-one", draft());

    await store.edit("conversation-one", { text: "reviewed" });
    store.acknowledgeReview("conversation-one");

    await expect(store.flush("conversation-one")).resolves.toEqual({ ok: true });
  });

  it("reset clears plaintext and fences delayed save, load, and undo callbacks", async () => {
    let resolveSave: ((value: Draft) => void) | undefined;
    let resolveLoad: ((value: Draft | undefined) => void) | undefined;
    const store = new DraftStore(async input => new Promise(resolve => { resolveSave = resolve; }), events, async () => new Promise(resolve => { resolveLoad = resolve; }));
    store.adopt("conversation-one", draft({ text: "secret" }));
    const save = store.edit("conversation-one", { text: "secret edit" });
    await vi.waitFor(() => expect(resolveSave).toBeTypeOf("function"));
    store.markSent("conversation-one", 0);
    await vi.waitFor(() => expect(resolveLoad).toBeTypeOf("function"));
    store.reset();
    resolveSave!(draft({ text: "old completion", revision: "2" }));
    resolveLoad!(draft({ text: "old load", revision: "2" }));
    await save;

    expect(store.get("conversation-one")).toBeUndefined();
    expect(store.localDrafts()).toEqual([]);
  });

  it("adopts an existing host draft returned during creation and retains newer local typing", async () => {
    let release!: () => void;
    const existing = draft({ id: "existing", conversationId: "existing-conversation", text: "existing host", revision: "4" });
    const store = new DraftStore(async () => new Promise(resolve => { release = () => resolve(existing); }), events, async () => existing);
    const { key, saved } = store.createNew("+15550001");
    await vi.waitFor(() => expect(release).toBeTypeOf("function"));
    const typed = store.edit(key, { text: "typed during creation" });
    release();

    await expect(saved).resolves.toMatchObject({ reviewRequired: true });
    await typed;
    expect(store.get(key)?.content.text).toBe("existing host");
    expect(store.retainedText(key)).toBe("typed during creation");
  });

  it("keeps a dirty destination unchanged when creation lands on its existing host draft", async () => {
    const existing = draft({ id: "existing", conversationId: "existing-conversation", text: "host", revision: "4" });
    const store = new DraftStore(async input => {
      if (!input.conversationId) return existing;
      return draft(input);
    }, events, async () => existing);
    store.adopt("existing-conversation", draft({ ...existing, text: "destination" }));
    store.hold("existing-conversation");
    await store.edit("existing-conversation", { text: "dirty destination" });

    const { key, saved } = store.createNew("+15550001");
    await expect(saved).resolves.toMatchObject({ reviewRequired: true });

    expect(store.get("existing-conversation")?.content.text).toBe("dirty destination");
    expect(store.get(key)).toMatchObject({ conversationId: "", id: "" });
    expect(store.retainedText("existing-conversation")).toBeUndefined();
  });

  it("retains every distinct moved copy after later edits without enabling undo", async () => {
    const hosts = [
      draft({ id: "destination-one", conversationId: "destination-one", text: "host one", revision: "2" }),
      draft({ id: "destination-two", conversationId: "destination-two", text: "host two", revision: "3" }),
    ];
    let index = 0;
    const store = new DraftStore(async () => { throw { code: "draft-moved", details: { conversationId: hosts[index].conversationId } }; }, events, async () => hosts[index++]);
    store.adopt("conversation-one", draft({ text: "start" }));

    await store.edit("conversation-one", { text: "first moved copy" });
    await store.edit("destination-one", { text: "second moved copy" });

    expect(store.hasUndo("destination-two")).toBe(false);
    expect(store.retainedText("destination-two")).toContain("first moved copy");
    expect(store.retainedText("destination-two")).toContain("second moved copy");
    await store.edit("destination-two", { text: "host edit" });
    expect(store.retainedText("destination-two")).toContain("first moved copy");
  });

  it("keeps a copy-only retained version after a successful-save move", async () => {
    let release!: () => void;
    let firstSave = true;
    const destination = draft({ id: "destination", conversationId: "conversation-two", text: "host", revision: "2" });
    const store = new DraftStore(async input => {
      if (!firstSave) return draft({ ...input, revision: "3" });
      firstSave = false;
      return new Promise(resolve => { release = () => resolve(destination); });
    }, events);
    store.adopt("conversation-one", draft({ text: "original" }));
    const first = store.edit("conversation-one", { text: "first local" });
    await vi.waitFor(() => expect(release).toBeTypeOf("function"));
    const newer = store.edit("conversation-one", { text: "newer local" });
    release();

    await first;
    await newer;
    expect(store.hasUndo("conversation-two")).toBe(false);
    expect(store.retainedText("conversation-two")).toBe("newer local");
    await store.edit("conversation-two", { text: "host edit" });
    expect(store.retainedText("conversation-two")).toBe("newer local");
  });

  it("uses the verified host content as the base for post-send edits", async () => {
    const writes: DraftInput[] = [];
    const concurrent = draft({ text: "other window text", revision: "12" });
    const store = new DraftStore(async input => {
      writes.push(input);
      return draft({ ...input, revision: "13" });
    }, events, async () => concurrent);
    store.adopt("conversation-one", draft({ text: "sent", revision: "10" }));

    store.markSent("conversation-one", 0, undefined, { text: "post-send" });
    await vi.waitFor(() => expect(writes).toHaveLength(1));

    expect(writes[0]).toMatchObject({ expectedRevision: "12", text: "post-send" });
    expect(store.retainedText("conversation-one")).toBe("other window text");
  });

  it("adopts a verified buffered create after an empty hydration snapshot", async () => {
    const created = draft({ text: "created after snapshot", revision: "1" });
    const store = new DraftStore(async input => draft(input), events, async () => created);
    store.applyAuthoritative(created);
    store.adopt("conversation-one", undefined);

    await vi.waitFor(() => expect(store.get("conversation-one")).toMatchObject({ id: "draft-one", content: { text: "created after snapshot" } }));
  });

  it("emits remote-update for structural and same-conversation identity host changes", async () => {
    const notices: string[] = [];
    const structural = draft({ recipientIds: ["+15550002"], revision: "2" });
    const store = new DraftStore(async () => { throw { code: "stale-draft" }; }, { ...events, notice: (_, event) => notices.push(event) }, async () => structural);
    store.adopt("conversation-one", draft({ text: "base" }));
    await store.edit("conversation-one", { text: "local" });
    store.applyAuthoritative(draft({ id: "new-id", text: "identity host", revision: "3" }));

    expect(notices).toContain("remote-update");
    expect(notices).not.toContain("moved");
  });

  it("clears a clean failed save state on retry", async () => {
    const store = new DraftStore(async () => { throw { message: "offline" }; }, events);
    store.adopt("conversation-one", draft());
    await store.edit("conversation-one", { text: "failed" });
    store.get("conversation-one")!.savedGeneration = store.get("conversation-one")!.generation;

    await expect(store.retry("conversation-one")).resolves.toEqual({ ok: true });
    expect(store.saveState("conversation-one")).toBe("idle");
  });

  it("flushes slots after a real failure and still returns that failure", async () => {
    const writes: string[] = [];
    const store = new DraftStore(async input => {
      writes.push(input.conversationId);
      if (input.conversationId === "conversation-two") throw { message: "disk full" };
      return draft({ ...input, revision: "2" });
    }, events);
    for (const key of ["conversation-one", "conversation-two", "conversation-three"])
      store.adopt(key, draft({ conversationId: key, id: key, text: "" }));
    await store.edit("conversation-one", { text: "one" });
    void store.edit("conversation-two", { text: "two" });
    void store.edit("conversation-three", { text: "three" });

    await expect(store.flushAll()).resolves.toEqual({ ok: false, error: "disk full", key: "conversation-two" });
    expect(writes).toContain("conversation-three");
  });

  it("retains the stored first-hydration conflict without relying on legacy recovery", async () => {
    const store = new DraftStore(async input => draft(input), events);
    await store.edit("conversation-one", { text: "local first", attachmentIds: ["local"] });
    store.adopt("conversation-one", draft({ text: "stored first", attachmentIds: ["stored"] }));

    expect(store.retainedText("conversation-one")).toBe("stored first");
    const outcome = await store.flush("conversation-one");
    expect(outcome).toEqual({ ok: false, error: "A stored draft conflicts with local edits. Review both versions before saving." });
    expect(outcome).not.toHaveProperty("reviewRequired");
  });

  it("coalesces rapid edits behind one in-flight save and settles every caller", async () => {
    let releaseFirst!: (saved: Draft) => void;
    const writes: DraftInput[] = [];
    const store = new DraftStore(async input => {
      writes.push(input);
      if (writes.length === 1) return new Promise(resolve => { releaseFirst = resolve; });
      return draft({ ...input, revision: String(writes.length + 1) });
    }, events);
    store.adopt("conversation-one", draft({ text: "" }));

    const first = store.edit("conversation-one", { text: "first" });
    await vi.waitFor(() => expect(writes).toHaveLength(1));
    const rapidEdits = [
      store.edit("conversation-one", { text: "second" }),
      store.edit("conversation-one", { text: "third" }),
      store.edit("conversation-one", { text: "latest" }),
    ];
    releaseFirst(draft({ ...writes[0], revision: "2" }));

    await expect(Promise.all([first, ...rapidEdits])).resolves.toEqual([{ ok: true }, { ok: true }, { ok: true }, { ok: true }]);
    expect(writes).toHaveLength(2);
    expect(writes[1]).toMatchObject({ text: "latest", expectedRevision: "2" });
  });

  it("coalesces two edits made in the same tick", async () => {
    let releaseFirst!: (saved: Draft) => void;
    const writes: DraftInput[] = [];
    const store = new DraftStore(async input => {
      writes.push(input);
      if (writes.length === 1) return new Promise(resolve => { releaseFirst = resolve; });
      return draft({ ...input, revision: "3" });
    }, events);
    store.adopt("conversation-one", draft({ text: "" }));

    const first = store.edit("conversation-one", { text: "first" });
    const second = store.edit("conversation-one", { text: "second" });
    await vi.waitFor(() => expect(writes).toHaveLength(1));
    expect(writes[0]).toMatchObject({ text: "second" });
    releaseFirst(draft({ ...writes[0], revision: "2" }));

    await expect(Promise.all([first, second])).resolves.toEqual([{ ok: true }, { ok: true }]);
    expect(writes).toHaveLength(1);
  });

  it("fails all coalesced callers without retrying after their pending save fails", async () => {
    let releaseFirst!: (saved: Draft) => void;
    const writes: DraftInput[] = [];
    const store = new DraftStore(async input => {
      writes.push(input);
      if (writes.length === 1) return new Promise(resolve => { releaseFirst = resolve; });
      if (writes.length === 2) throw { code: "io", message: "disk full" };
      return draft({ ...input, revision: String(writes.length + 1) });
    }, events);
    store.adopt("conversation-one", draft({ text: "" }));

    const first = store.edit("conversation-one", { text: "first" });
    await vi.waitFor(() => expect(writes).toHaveLength(1));
    const rapidEdits = [
      store.edit("conversation-one", { text: "second" }),
      store.edit("conversation-one", { text: "latest" }),
    ];
    releaseFirst(draft({ ...writes[0], revision: "2" }));

    await expect(first).resolves.toEqual({ ok: true });
    await expect(Promise.all(rapidEdits)).resolves.toEqual([
      { ok: false, error: "disk full" },
      { ok: false, error: "disk full" },
    ]);
    expect(writes).toHaveLength(2);
  });

  it("flush waits for the latest coalesced content", async () => {
    const releases: Array<(saved: Draft) => void> = [];
    const writes: DraftInput[] = [];
    const store = new DraftStore(async input => {
      writes.push(input);
      return new Promise(resolve => { releases.push(resolve); });
    }, events);
    store.adopt("conversation-one", draft({ text: "" }));

    void store.edit("conversation-one", { text: "first" });
    await vi.waitFor(() => expect(writes).toHaveLength(1));
    void store.edit("conversation-one", { text: "latest" });
    const flushing = store.flush("conversation-one");
    releases[0](draft({ ...writes[0], revision: "2" }));
    await vi.waitFor(() => expect(writes).toHaveLength(2));
    let flushed = false;
    void flushing.then(() => { flushed = true; });
    await Promise.resolve();
    expect(flushed).toBe(false);
    releases[1](draft({ ...writes[1], revision: "3" }));

    await expect(flushing).resolves.toEqual({ ok: true });
    expect(writes[1]).toMatchObject({ text: "latest", expectedRevision: "2" });
  });

});

describe("DraftStore stale-send review reconciliation", () => {
  const content = (text: string, recipientIds = ["+15550001"]) => ({ text, recipientIds, attachmentIds: [] });

  it("keeps the original unsent body and next message as copy-only retained text", () => {
    const store = new DraftStore(async input => draft(input), events);
    store.adopt("conversation-one", draft({ text: "current" }));

    store.reconcileForReview("conversation-one", draft({ text: "host", revision: "2" }), [content("original unsent"), content("next message")]);

    expect(store.retainedTexts("conversation-one")).toEqual(["original unsent", "next message"]);
    expect(store.hasUndo("conversation-one")).toBe(false);
  });

  it("adopts the authoritative host body and recipients without any send or write", async () => {
    const persist = vi.fn(async (input: DraftInput) => draft(input));
    const loadDraft = vi.fn(async () => undefined);
    const store = new DraftStore(persist, events, loadDraft);
    store.adopt("conversation-one", draft({ text: "local stale", recipientIds: ["+15550001"] }));
    const host = draft({ text: "host body", recipientIds: ["+15550002"], revision: "5" });

    store.reconcileForReview("conversation-one", host, [content("local stale")]);

    expect(store.get("conversation-one")).toMatchObject({ id: "draft-one", revision: "5", content: { text: "host body", recipientIds: ["+15550002"] } });
    expect(persist).not.toHaveBeenCalled();
    expect(loadDraft).not.toHaveBeenCalled();
  });

  it("blocks flush with review until the reviewed host state is acknowledged", async () => {
    const persist = vi.fn(async (input: DraftInput) => draft(input));
    const store = new DraftStore(persist, events);
    store.adopt("conversation-one", draft({ text: "local" }));

    const outcome = store.reconcileForReview("conversation-one", draft({ text: "host", revision: "2" }), []);
    expect(outcome).toEqual({ ok: false, error: "Draft changed in another window. Review the retained text before sending.", reviewRequired: true, key: "conversation-one" });
    await expect(store.flush("conversation-one")).resolves.toMatchObject({ ok: false, reviewRequired: true });

    store.acknowledgeReview("conversation-one");
    await expect(store.flush("conversation-one")).resolves.toEqual({ ok: true });
    expect(persist).not.toHaveBeenCalled();
  });

  it("settles a held send and a pending sent verification so the reviewed host is not blocked", () => {
    const store = new DraftStore(async input => draft(input), events, async () => undefined);
    store.adopt("conversation-one", draft({ text: "sent" }));
    store.markSent("conversation-one", 0);
    expect(store.get("conversation-one")?.held).toBe(true);

    store.reconcileForReview("conversation-one", draft({ text: "host", revision: "3" }), [content("sent")]);

    expect(store.get("conversation-one")).toMatchObject({ held: false, content: { text: "host" } });
    expect(store.retainedTexts("conversation-one")).toEqual(["sent"]);
  });

  it("retains copies and fails not-found when the host is absent, without recreating the draft", async () => {
    const persist = vi.fn(async (input: DraftInput) => draft(input));
    const store = new DraftStore(persist, events, async () => undefined);
    store.adopt("conversation-one", draft({ text: "local" }));
    store.hold("conversation-one");

    const outcome = store.reconcileForReview("conversation-one", undefined, [content("stale send"), content("next")]);

    expect(outcome).toEqual({ ok: false, error: "Draft no longer exists.", key: "conversation-one" });
    expect(store.get("conversation-one")).toMatchObject({ id: "draft-one", held: false, error: { code: "not-found" } });
    expect(store.retainedTexts("conversation-one")).toEqual(["stale send", "next"]);
    expect(store.saveState("conversation-one")).toBe("failed");
    await expect(store.flush("conversation-one")).resolves.toEqual({ ok: false, error: "Draft no longer exists." });
    expect(persist).not.toHaveBeenCalled();
  });

  it("keeps the dirty destination's own edits and retains the source copy there when adoption would collide", async () => {
    const persist = vi.fn(async (input: DraftInput) => draft(input));
    const store = new DraftStore(persist, events);
    store.adopt("conversation-two", draft({ id: "destination", conversationId: "conversation-two", text: "destination" }));
    store.hold("conversation-two");
    await store.edit("conversation-two", { text: "destination dirty" });
    store.adopt("conversation-one", draft({ text: "source local" }));
    const writesBefore = persist.mock.calls.length;

    const outcome = store.reconcileForReview(
      "conversation-one",
      draft({ id: "destination", conversationId: "conversation-two", text: "host", revision: "2" }),
      [content("stale send")],
    );

    expect(outcome).toEqual({ ok: false, error: "Draft was moved to a conversation with unsaved edits. Your text is kept for copying.", key: "conversation-one" });
    expect(store.get("conversation-two")?.content.text).toBe("destination dirty");
    expect(store.retainedText("conversation-two")).toContain("source local");
    await expect(store.flush("conversation-one")).resolves.toMatchObject({ ok: false });
    expect(persist.mock.calls.length).toBe(writesBefore);
  });

  it("emits the affected key and changed event even when the key stays the same", () => {
    const changed = vi.fn();
    const notices: Array<[string, string]> = [];
    const store = new DraftStore(async input => draft(input), { changed, rekeyed: () => {}, notice: (key, event) => notices.push([key, event]) });
    store.adopt("conversation-one", draft({ text: "local" }));
    changed.mockClear();

    store.reconcileForReview("conversation-one", draft({ text: "host", revision: "2" }), []);

    expect(changed).toHaveBeenCalled();
    expect(notices).toEqual([["conversation-one", "remote-update"]]);
  });
});


/** A promise the test resolves or rejects itself, so the order of host replies is explicit. */
const deferred = <T,>() => {
  let resolve!: (value: T) => void;
  let reject!: (error: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
};

/** Lets every queued microtask run (a fixed number of turns, no timer), so a promise that would settle early has done so. */
const drainMicrotasks = async () => {
  for (let turn = 0; turn < 50; turn += 1) await Promise.resolve();
};

describe("own recipient move", () => {
  /** The persisted draft the user moves: text, an attachment, and recipient +15550001. */
  const stored = () => draft({ id: "draft-a", conversationId: "conv-a", text: "stored text", attachmentIds: ["file-1"], recipientIds: ["+15550001"], revision: "1" });
  /** The destination draft the host returns for a fork of `stored`: a new id and conversation, revision + 1. */
  const fork = (recipientIds: string[], overrides: Partial<Draft> = {}) =>
    draft({ id: "draft-b", conversationId: "conv-b", text: "stored text", attachmentIds: ["file-1"], recipientIds, revision: "2", ...overrides });

  it("installs a pure move to a fork with no review, then writes later edits to the fork", async () => {
    const rekeyed = vi.fn();
    const persist = vi.fn(async (input: DraftInput) => fork(input.recipientIds));
    const store = new DraftStore(persist, { changed: () => {}, rekeyed });
    store.adopt("conv-a", stored());

    expect(await store.edit("conv-a", { recipientIds: ["+15550002"] })).toEqual({ ok: true });

    expect(rekeyed).toHaveBeenCalledExactlyOnceWith("conv-a", "conv-b");
    expect(store.get("conv-b")).toMatchObject({ id: "draft-b", revision: "2", content: { text: "stored text", recipientIds: ["+15550002"] } });
    expect(store.retainedTexts("conv-b")).toEqual([]);
    await store.edit("conv-b", { text: "next" });
    expect(persist).toHaveBeenLastCalledWith({ id: "draft-b", conversationId: "conv-b", text: "next", recipientIds: ["+15550002"], attachmentIds: ["file-1"], expectedRevision: "2" });
  });

  it("does not resurrect the displaced source draft after a quiet move", async () => {
    const original = stored();
    const store = new DraftStore(async (input: DraftInput) => fork(input.recipientIds), events);
    store.adopt("conv-a", original);
    expect(await store.edit("conv-a", { recipientIds: ["+15550002"] })).toEqual({ ok: true });

    store.adopt("conv-a", original);
    expect(store.get("conv-a")?.id ?? "").toBe("");
    expect(store.get("conv-a")?.content.text ?? "").toBe("");
    expect(store.get("conv-b")).toMatchObject({ id: "draft-b", revision: "2", content: { text: "stored text", recipientIds: ["+15550002"] } });

    store.adopt("conv-a", draft({ id: "draft-a-next", conversationId: "conv-a", text: "new draft", recipientIds: [], revision: "1" }));
    expect(store.get("conv-a")).toMatchObject({ id: "draft-a-next", content: { text: "new draft" } });
  });

  it("writes a second recipient commit made during the first move to the fork's id and revision, without the removed recipient", async () => {
    const first = deferred<Draft>();
    const persist = vi.fn((input: DraftInput) => (persist.mock.calls.length === 1 ? first.promise : Promise.resolve(fork(input.recipientIds, { revision: "3" }))));
    const store = new DraftStore(persist, events);
    store.adopt("conv-a", stored());

    const firstMove = store.edit("conv-a", { recipientIds: ["+15550001", "+15550004"] });
    await vi.waitFor(() => expect(persist).toHaveBeenCalledTimes(1));
    const secondMove = store.edit("conv-a", { recipientIds: ["+15550001"] });
    first.resolve(fork(["+15550001", "+15550004"]));

    expect(await firstMove).toEqual({ ok: true });
    expect(await secondMove).toEqual({ ok: true });
    expect(persist).toHaveBeenCalledTimes(2);
    expect(persist.mock.calls[1]?.[0]).toEqual({ id: "draft-b", conversationId: "conv-b", text: "stored text", recipientIds: ["+15550001"], attachmentIds: ["file-1"], expectedRevision: "2" });
    expect(store.get("conv-b")?.revision).toBe("3");
  });

  it("keeps a text edit made during the move and writes it to the fork's id and revision", async () => {
    const first = deferred<Draft>();
    const persist = vi.fn((input: DraftInput) => (persist.mock.calls.length === 1 ? first.promise : Promise.resolve(fork(input.recipientIds, { text: input.text, revision: "3" }))));
    const store = new DraftStore(persist, events);
    store.adopt("conv-a", stored());

    const move = store.edit("conv-a", { recipientIds: ["+15550002"] });
    await vi.waitFor(() => expect(persist).toHaveBeenCalledTimes(1));
    const typing = store.edit("conv-a", { text: "newer" });
    first.resolve(fork(["+15550002"]));

    expect(await move).toEqual({ ok: true });
    expect(await typing).toEqual({ ok: true });
    expect(persist.mock.calls[1]?.[0]).toEqual({ id: "draft-b", conversationId: "conv-b", text: "newer", recipientIds: ["+15550002"], attachmentIds: ["file-1"], expectedRevision: "2" });
  });

  it("keeps the review path when the fork merges text into a clean destination, and writes nothing before the user reconciles", async () => {
    const first = deferred<Draft>();
    const persist = vi.fn(() => first.promise);
    const store = new DraftStore(persist, events);
    store.adopt("conv-b", draft({ id: "draft-b", conversationId: "conv-b", text: "dest text", attachmentIds: [], recipientIds: ["+15550002"], revision: "1" }));
    store.adopt("conv-a", stored());

    const move = store.edit("conv-a", { recipientIds: ["+15550002"] });
    await vi.waitFor(() => expect(persist).toHaveBeenCalledTimes(1));
    const typing = store.edit("conv-a", { text: "typed during move" });
    first.resolve(fork(["+15550002"], { text: "dest text\n\nstored text", revision: "3" }));

    expect(await move).toMatchObject({ ok: false, reviewRequired: true });
    expect(store.retainedTexts("conv-b")).toContain("typed during move");
    expect(await typing).toEqual({ ok: true });
    expect(await store.flush("conv-b")).toMatchObject({ reviewRequired: true });
    expect(persist).toHaveBeenCalledTimes(1);
  });

  it("keeps the review path when the fork merges attachments into a clean destination", async () => {
    const persist = vi.fn(async (input: DraftInput) => fork(input.recipientIds, { attachmentIds: ["file-2", "file-1"] }));
    const store = new DraftStore(persist, events);
    store.adopt("conv-b", draft({ id: "draft-b", conversationId: "conv-b", text: "stored text", attachmentIds: ["file-2"], recipientIds: ["+15550002"], revision: "1" }));
    store.adopt("conv-a", stored());

    expect(await store.edit("conv-a", { recipientIds: ["+15550002"] })).toMatchObject({ ok: false, reviewRequired: true });
    expect(await store.flush("conv-b")).toMatchObject({ ok: false, reviewRequired: true });
    expect(persist).toHaveBeenCalledTimes(1);
  });

  it("keeps the whole newer edit when the same move is hydrated before its reply", async () => {
    const first = deferred<Draft>();
    const followUp = deferred<Draft>();
    let followUpSettled = false;
    const followUpWrite = followUp.promise.then(saved => {
      followUpSettled = true;
      return saved;
    });
    const persist = vi.fn((input: DraftInput) => (persist.mock.calls.length === 1 ? first.promise : followUpWrite));
    const store = new DraftStore(persist, events);
    store.adopt("conv-a", stored());

    const move = store.edit("conv-a", { recipientIds: ["+15550001", "+15550004"] });
    await vi.waitFor(() => expect(persist).toHaveBeenCalledTimes(1));
    const newer = store.edit("conv-a", { recipientIds: ["+15550004"], text: "newer", attachmentIds: ["file-1", "file-3"], gatewayId: "gateway-two", groupName: "Crew" });
    store.adopt("conv-b", fork(["+15550001", "+15550004"]));
    first.resolve(fork(["+15550001", "+15550004"]));

    expect(await move).toEqual({ ok: true });
    const settledBeforeWrite: string[] = [];
    void newer.then(() => { if (!followUpSettled) settledBeforeWrite.push("edit"); });
    const flushing = store.flush("conv-b");
    void flushing.then(() => { if (!followUpSettled) settledBeforeWrite.push("flush"); });
    await vi.waitFor(() => expect(persist).toHaveBeenCalledTimes(2));
    await drainMicrotasks();
    expect(settledBeforeWrite).toEqual([]);

    followUp.resolve(fork(["+15550004"], { text: "newer", attachmentIds: ["file-1", "file-3"], gatewayId: "gateway-two", groupName: "Crew", revision: "3" }));
    expect(await newer).toEqual({ ok: true });
    expect(await flushing).toEqual({ ok: true });
    expect(settledBeforeWrite).toEqual([]);
    expect(persist).toHaveBeenCalledTimes(2);
    expect(persist.mock.calls[1]?.[0]).toEqual({ id: "draft-b", conversationId: "conv-b", text: "newer", recipientIds: ["+15550004"], attachmentIds: ["file-1", "file-3"], gatewayId: "gateway-two", groupName: "Crew", expectedRevision: "2" });
  });

  it("uses the generation submitted by the successful retry", async () => {
    const first = deferred<Draft>();
    const persist = vi.fn((input: DraftInput) => (persist.mock.calls.length === 1 ? first.promise : Promise.resolve(fork(input.recipientIds, { text: input.text, revision: "3" }))));
    const loadDraft = vi.fn(async () => stored());
    const store = new DraftStore(persist, events, loadDraft);
    store.adopt("conv-a", stored());

    const move = store.edit("conv-a", { recipientIds: ["+15550002"] });
    await vi.waitFor(() => expect(persist).toHaveBeenCalledTimes(1));
    const typing = store.edit("conv-a", { text: "newer" });
    first.reject({ code: "stale-draft", message: "Draft is stale." });

    expect(await move).toEqual({ ok: true });
    expect(await typing).toEqual({ ok: true });
    expect(persist).toHaveBeenCalledTimes(2);
    expect(persist.mock.calls[1]?.[0]).toEqual({ id: "draft-a", conversationId: "conv-a", text: "newer", recipientIds: ["+15550002"], attachmentIds: ["file-1"], expectedRevision: "1" });
    expect(store.get("conv-b")).toMatchObject({ id: "draft-b", revision: "3", content: { text: "newer" } });
    expect(await store.flush("conv-b")).toEqual({ ok: true });
    expect(persist).toHaveBeenCalledTimes(2);
  });

  it.each([
    ["a third recipient set", ["+15550002"], ["+15550009"]],
    ["an empty submitted set", [], []],
  ])("reviews a moved reply that does not match the submitted recipient set (%s)", async (_label, submittedRecipients, replyRecipients) => {
    const persist = vi.fn(async () => fork(replyRecipients));
    const store = new DraftStore(persist, events);
    store.adopt("conv-a", stored());

    expect(await store.edit("conv-a", { recipientIds: submittedRecipients })).toMatchObject({ ok: false, reviewRequired: true });
  });

  it("reviews a move when the existing destination contributed an attachment even if the returned IDs match the submission", async () => {
    const persist = vi.fn(async (input: DraftInput) => fork(input.recipientIds));
    const store = new DraftStore(persist, events);
    store.adopt("conv-b", draft({ id: "draft-b", conversationId: "conv-b", text: "stored text", attachmentIds: ["file-1"], recipientIds: ["+15550002"], revision: "1" }));
    store.adopt("conv-a", stored());

    expect(await store.edit("conv-a", { recipientIds: ["+15550002"] })).toMatchObject({ ok: false, reviewRequired: true });
  });

  it("does not replace a host merge with a queued source edit", async () => {
    const first = deferred<Draft>();
    const persist = vi.fn(() => first.promise);
    const store = new DraftStore(persist, events);
    store.adopt("conv-b", draft({ id: "draft-b", conversationId: "conv-b", text: "dest text", attachmentIds: [], recipientIds: ["+15550002"], revision: "1" }));
    store.adopt("conv-a", stored());

    const move = store.edit("conv-a", { recipientIds: ["+15550002"] });
    await vi.waitFor(() => expect(persist).toHaveBeenCalledTimes(1));
    const typing = store.edit("conv-a", { text: "typed again" });
    first.resolve(fork(["+15550002"], { text: "dest text\n\nstored text", revision: "2" }));

    expect(await move).toMatchObject({ ok: false, reviewRequired: true });
    expect(await typing).toEqual({ ok: true });
    expect(persist).toHaveBeenCalledTimes(1);
    expect(store.get("conv-b")?.content.text).toBe("dest text\n\nstored text");
    expect(store.retainedTexts("conv-b")).toContain("typed again");
    expect(await store.flush("conv-b")).toMatchObject({ ok: false, reviewRequired: true });
  });

  /**
   * An own move out of an established conversation A, then A is reopened as a new draft and both A and B are written, then
   * B returns to A. `eventFirst` hydrates B with the reply's state before the reply arrives (the fold path).
   */
  const moveAndReopen = async (eventFirst: boolean) => {
    const first = deferred<Draft>();
    const persist = vi.fn((input: DraftInput) => (persist.mock.calls.length === 1 ? first.promise : Promise.resolve(draft({ ...input, revision: String(Number(input.expectedRevision) + 1) }))));
    const { end } = stubComposeHost({ end: async () => draft({ id: "draft-a2", conversationId: "conv-a", text: "b typed", recipientIds: [], revision: "4" }) });
    const store = new DraftStore(persist, events);
    store.adopt("conv-a", stored());

    const move = store.edit("conv-a", { recipientIds: ["+15550002"] });
    await vi.waitFor(() => expect(persist).toHaveBeenCalledTimes(1));
    if (eventFirst) store.adopt("conv-b", fork(["+15550002"]));
    first.resolve(fork(["+15550002"]));
    expect(await move).toEqual({ ok: true });

    store.adopt("conv-a", draft({ id: "draft-a2", conversationId: "conv-a", text: "new on a", recipientIds: [], revision: "1" }));
    await store.edit("conv-a", { text: "a typed" });
    await store.edit("conv-b", { text: "b typed" });
    expect(persist.mock.calls[1]?.[0]).toMatchObject({ id: "draft-a2", conversationId: "conv-a", text: "a typed", expectedRevision: "1" });
    expect(persist.mock.calls[2]?.[0]).toMatchObject({ id: "draft-b", conversationId: "conv-b", text: "b typed", expectedRevision: "2" });

    expect(await store.endComposeIntent("conv-b", "conv-a")).toEqual({ ok: true });
    expect(end).toHaveBeenCalledWith(expect.objectContaining({ id: "draft-b", conversationId: "conv-b", expectedRevision: "3", returnToConversationId: "conv-a" }));
    expect(store.get("conv-a")).toMatchObject({ id: "draft-a2", revision: "4" });
    expect(store.get("conv-b")).toBeUndefined();
  };

  it("an own move from an established conversation leaves that conversation addressable when the reply folds into a hydrated destination", async () => {
    await moveAndReopen(true);
  });

  it("an own move from an established conversation leaves that conversation addressable when the reply arrives first (guard)", async () => {
    await moveAndReopen(false);
  });

  it("an own move that reviews against a newer destination leaves the source conversation addressable", async () => {
    const first = deferred<Draft>();
    const persist = vi.fn((input: DraftInput) => (persist.mock.calls.length === 1 ? first.promise : Promise.resolve(draft({ ...input, revision: String(Number(input.expectedRevision) + 1) }))));
    const store = new DraftStore(persist, events);
    store.adopt("conv-a", stored());

    const move = store.edit("conv-a", { recipientIds: ["+15550002"] });
    await vi.waitFor(() => expect(persist).toHaveBeenCalledTimes(1));
    store.adopt("conv-b", fork(["+15550002"], { text: "newer", revision: "3" }));
    first.resolve(fork(["+15550002"], { revision: "2" }));
    expect(await move).toMatchObject({ ok: false, reviewRequired: true, key: "conv-b" });

    store.adopt("conv-a", draft({ id: "draft-a2", conversationId: "conv-a", text: "new on a", recipientIds: [], revision: "1" }));
    await store.edit("conv-a", { text: "a typed" });
    await store.edit("conv-b", { text: "b typed" });
    expect(persist.mock.calls[1]?.[0]).toMatchObject({ id: "draft-a2", conversationId: "conv-a", text: "a typed", expectedRevision: "1" });
    expect(persist.mock.calls[2]?.[0]).toMatchObject({ id: "draft-b", conversationId: "conv-b", text: "b typed", expectedRevision: "3" });
  });

  it("an explicit retry after a move review goes through the stale catch-up and writes once at the host's revision", async () => {
    const persist = vi.fn((input: DraftInput) => {
      if (input.conversationId === "conv-a") return Promise.resolve(draft({ id: "draft-b", conversationId: "conv-b", text: "dest text\n\nstored text", attachmentIds: [], recipientIds: ["+15550002"], revision: "2" }));
      if (input.expectedRevision === "1" && persist.mock.calls.length === 1) return Promise.reject({ code: "offline", message: "Offline." });
      if (input.expectedRevision === "1") return Promise.reject({ code: "stale-draft", message: "Draft is stale." });
      return Promise.resolve(draft({ ...input, revision: "3" }));
    });
    const loadDraft = vi.fn(async () => draft({ id: "draft-b", conversationId: "conv-b", text: "dest text\n\nstored text", attachmentIds: [], recipientIds: ["+15550002"], revision: "2" }));
    const store = new DraftStore(persist, events, loadDraft);
    store.adopt("conv-b", draft({ id: "draft-b", conversationId: "conv-b", text: "dest text", attachmentIds: [], recipientIds: ["+15550002"], revision: "1" }));
    store.adopt("conv-a", draft({ id: "draft-a", conversationId: "conv-a", text: "stored text", attachmentIds: [], recipientIds: ["+15550001"], revision: "1" }));
    await store.edit("conv-b", { text: "dest typed" });

    expect(await store.edit("conv-a", { recipientIds: ["+15550002"] })).toMatchObject({ ok: false, reviewRequired: true });
    expect(await store.retry("conv-b")).toEqual({ ok: true });
    expect(loadDraft).toHaveBeenCalledTimes(1);
    expect(persist).toHaveBeenCalledTimes(4);
    expect(persist).toHaveBeenLastCalledWith(expect.objectContaining({ id: "draft-b", conversationId: "conv-b", text: "dest typed", expectedRevision: "2" }));
  });

  it("a stale rejection after a move merged into a dirty destination keeps the file the host attached, with no destructive retry", async () => {
    const destinationWrite = deferred<Draft>();
    const moveReply = deferred<Draft>();
    const persist = vi.fn((input: DraftInput) => {
      if (input.conversationId === "conv-a") return moveReply.promise;
      if (input.expectedRevision === "1" && persist.mock.calls.length === 1) return destinationWrite.promise;
      if (input.expectedRevision === "1") return Promise.reject({ code: "stale-draft", message: "Draft is stale." });
      return Promise.resolve(draft({ ...input, revision: "4" }));
    });
    const loadDraft = vi.fn(async () => draft({ id: "draft-b", conversationId: "conv-b", text: "dest text\n\nstored text", attachmentIds: ["file-x"], recipientIds: ["+15550002"], revision: "3" }));
    const store = new DraftStore(persist, events, loadDraft);
    store.adopt("conv-b", draft({ id: "draft-b", conversationId: "conv-b", text: "dest text", attachmentIds: [], recipientIds: ["+15550002"], revision: "1" }));
    store.adopt("conv-a", draft({ id: "draft-a", conversationId: "conv-a", text: "stored text", attachmentIds: [], recipientIds: ["+15550001"], revision: "1" }));

    const typedB = store.edit("conv-b", { text: "dest typed" });
    await vi.waitFor(() => expect(persist).toHaveBeenCalledTimes(1));
    const move = store.edit("conv-a", { recipientIds: ["+15550002"] });
    await vi.waitFor(() => expect(persist).toHaveBeenCalledTimes(2));
    moveReply.resolve(draft({ id: "draft-b", conversationId: "conv-b", text: "dest text\n\nstored text", attachmentIds: ["file-x"], recipientIds: ["+15550002"], revision: "3" }));
    expect(await move).toMatchObject({ ok: false, reviewRequired: true });

    destinationWrite.reject({ code: "stale-draft", message: "Draft is stale." });
    expect(await typedB).toMatchObject({ ok: false, reviewRequired: true });
    expect(loadDraft).toHaveBeenCalledTimes(1);
    expect(persist).toHaveBeenCalledTimes(2);
    expect(store.get("conv-b")).toMatchObject({ id: "draft-b", revision: "3", content: { attachmentIds: ["file-x"] } });
    expect(store.retainedTexts("conv-b")).toContain("dest typed");

    expect(await store.edit("conv-b", { text: "next" })).toEqual({ ok: true });
    expect(persist).toHaveBeenLastCalledWith(expect.objectContaining({ id: "draft-b", conversationId: "conv-b", text: "next", attachmentIds: ["file-x"], expectedRevision: "3" }));
  });

  it("a stale rejection after a text-only merge into a dirty destination retries with the source-only file (guard)", async () => {
    const destinationWrite = deferred<Draft>();
    const moveReply = deferred<Draft>();
    const persist = vi.fn((input: DraftInput) => {
      if (input.conversationId === "conv-a") return moveReply.promise;
      if (input.expectedRevision === "1" && persist.mock.calls.length === 1) return destinationWrite.promise;
      if (input.expectedRevision === "1") return Promise.reject({ code: "stale-draft", message: "Draft is stale." });
      return Promise.resolve(draft({ ...input, revision: "3" }));
    });
    const loadDraft = vi.fn(async () => draft({ id: "draft-b", conversationId: "conv-b", text: "dest text\n\nstored text", attachmentIds: [], recipientIds: ["+15550002"], revision: "2" }));
    const store = new DraftStore(persist, events, loadDraft);
    store.adopt("conv-b", draft({ id: "draft-b", conversationId: "conv-b", text: "dest text", attachmentIds: [], recipientIds: ["+15550002"], revision: "1" }));
    store.adopt("conv-a", draft({ id: "draft-a", conversationId: "conv-a", text: "stored text", attachmentIds: ["file-s"], recipientIds: ["+15550001"], revision: "1" }));

    const typedB = store.edit("conv-b", { text: "dest typed" });
    await vi.waitFor(() => expect(persist).toHaveBeenCalledTimes(1));
    const move = store.edit("conv-a", { recipientIds: ["+15550002"] });
    await vi.waitFor(() => expect(persist).toHaveBeenCalledTimes(2));
    moveReply.resolve(draft({ id: "draft-b", conversationId: "conv-b", text: "dest text\n\nstored text", attachmentIds: [], recipientIds: ["+15550002"], revision: "2" }));
    expect(await move).toMatchObject({ ok: false, reviewRequired: true });

    destinationWrite.reject({ code: "stale-draft", message: "Draft is stale." });
    expect(await typedB).toMatchObject({ ok: true });
    expect(persist).toHaveBeenCalledTimes(3);
    expect(persist).toHaveBeenLastCalledWith(expect.objectContaining({ id: "draft-b", conversationId: "conv-b", text: "dest typed", attachmentIds: ["file-s"], expectedRevision: "2" }));
  });

  it("a move onto a newer destination that became dirty keeps its base and takes the source-only file", async () => {
    const first = deferred<Draft>();
    const destinationWrite = deferred<Draft>();
    const persist = vi.fn((input: DraftInput) => {
      if (input.conversationId === "conv-a") return first.promise;
      if (input.text === "b typed") return destinationWrite.promise;
      return Promise.resolve(draft({ ...input, revision: "5" }));
    });
    const store = new DraftStore(persist, events);
    store.adopt("conv-a", draft({ id: "draft-a", conversationId: "conv-a", text: "stored text", attachmentIds: ["file-s"], recipientIds: ["+15550001"], revision: "1" }));
    const move = store.edit("conv-a", { recipientIds: ["+15550002"] });
    await vi.waitFor(() => expect(persist).toHaveBeenCalledTimes(1));

    store.adopt("conv-b", draft({ id: "draft-b", conversationId: "conv-b", text: "newer", attachmentIds: [], recipientIds: ["+15550002"], revision: "3" }));
    const typed = store.edit("conv-b", { text: "b typed" });
    await vi.waitFor(() => expect(persist).toHaveBeenCalledTimes(2));
    first.resolve(draft({ id: "draft-b", conversationId: "conv-b", text: "stored text", attachmentIds: ["file-s"], recipientIds: ["+15550002"], revision: "2" }));

    expect(await move).toMatchObject({ ok: false, reviewRequired: true, key: "conv-b" });
    expect(store.get("conv-b")).toMatchObject({ id: "draft-b", revision: "3", content: { text: "b typed", attachmentIds: ["file-s"] } });
    destinationWrite.resolve(draft({ id: "draft-b", conversationId: "conv-b", text: "b typed", attachmentIds: [], recipientIds: ["+15550002"], revision: "4" }));
    await typed;
    // The union is unsaved: the slot stays dirty after its in-flight write settles, and the next explicit edit writes it.
    expect(persist).toHaveBeenCalledTimes(2);
    expect(store.get("conv-b")).toMatchObject({ id: "draft-b", revision: "4", content: { attachmentIds: ["file-s"] } });
    await store.edit("conv-b", { text: "next" });
    expect(persist).toHaveBeenCalledTimes(3);
    expect(persist).toHaveBeenLastCalledWith(expect.objectContaining({ id: "draft-b", conversationId: "conv-b", text: "next", attachmentIds: ["file-s"], expectedRevision: "4" }));
  });

  it("a move whose reply carries a route the submission did not have is reviewed, not quiet, when no destination is held locally", async () => {
    const persist = vi.fn(async (input: DraftInput) => fork(input.recipientIds, { gatewayId: "gateway-b", simId: "sim-b" }));
    const store = new DraftStore(persist, events);
    store.adopt("conv-a", stored());

    expect(await store.edit("conv-a", { recipientIds: ["+15550002"] })).toMatchObject({ ok: false, reviewRequired: true });
    expect(persist).toHaveBeenCalledTimes(1);
    expect(store.get("conv-b")).toMatchObject({ id: "draft-b", content: { gatewayId: "gateway-b", simId: "sim-b" } });
  });

  it("a pure move whose reply repeats the submitted route stays quiet (guard)", async () => {
    const persist = vi.fn(async (input: DraftInput) => fork(input.recipientIds, { gatewayId: input.gatewayId, simId: input.simId }));
    const store = new DraftStore(persist, events);
    store.adopt("conv-a", stored());

    expect(await store.edit("conv-a", { recipientIds: ["+15550002"], gatewayId: "gateway-a", simId: "sim-a" })).toEqual({ ok: true });
    expect(persist).toHaveBeenCalledTimes(1);
    expect(store.get("conv-b")).toMatchObject({ id: "draft-b", revision: "2", content: { gatewayId: "gateway-a", simId: "sim-a" } });
  });

  it("keeps the review path when the source is held during the move", async () => {
    const first = deferred<Draft>();
    const persist = vi.fn(() => first.promise);
    const store = new DraftStore(persist, events);
    store.adopt("conv-a", stored());
    const source = store.get("conv-a");

    const move = store.edit("conv-a", { recipientIds: ["+15550002"] });
    await vi.waitFor(() => expect(persist).toHaveBeenCalledTimes(1));
    store.hold("conv-a");
    first.resolve(fork(["+15550002"]));

    expect(await move).toMatchObject({ ok: false, reviewRequired: true });
    expect(store.get("conv-a")).toBe(source);
    expect(source).toMatchObject({ key: "conv-a", id: "draft-a", revision: "1", held: true });
    expect(store.get("conv-b")).toBeUndefined();
    expect(store.retainedTexts("conv-a")).toContain("stored text");
    expect(await store.flush("conv-a")).toMatchObject({ ok: false });
    expect(persist).toHaveBeenCalledTimes(1);
  });

  it("refuses to fold onto a held destination, leaves its send to settle, and keeps the review path", async () => {
    const persist = vi.fn(async (input: DraftInput) => fork(input.recipientIds));
    const store = new DraftStore(persist, events);
    store.adopt("conv-b", draft({ id: "draft-b", conversationId: "conv-b", text: "dest text", attachmentIds: [], recipientIds: ["+15550002"], revision: "1" }));
    store.adopt("conv-a", stored());
    store.hold("conv-b");

    expect(await store.edit("conv-a", { recipientIds: ["+15550002"] })).toMatchObject({ ok: false, reviewRequired: true });
    expect(store.get("conv-b")).toMatchObject({ id: "draft-b", content: { text: "dest text" } });
    expect(store.retainedTexts("conv-b")).toContain("stored text");
    store.release("conv-b");
    expect(store.get("conv-b")?.held).toBe(false);
  });

  it("keeps the review path when the destination has a pending sent verification", async () => {
    const persist = vi.fn(async (input: DraftInput) => fork(input.recipientIds));
    const verified = deferred<Draft | undefined>();
    const loadDraft = vi.fn(() => verified.promise);
    const store = new DraftStore(persist, events, loadDraft);
    store.adopt("conv-b", draft({ id: "draft-b", conversationId: "conv-b", text: "dest text", attachmentIds: [], recipientIds: ["+15550002"], revision: "1" }));
    store.markSent("conv-b", 1);
    const destination = store.get("conv-b");
    store.adopt("conv-a", stored());

    expect(await store.edit("conv-a", { recipientIds: ["+15550002"] })).toMatchObject({ ok: false, reviewRequired: true });
    expect(store.get("conv-b")).toBe(destination);
    expect(destination).toMatchObject({ id: "draft-b", revision: "1", held: true });
    expect(persist).toHaveBeenCalledTimes(1);

    verified.resolve(draft({ id: "draft-b", conversationId: "conv-b", text: "dest text", attachmentIds: [], recipientIds: ["+15550002"], revision: "1" }));
    await drainMicrotasks();
    expect(loadDraft).toHaveBeenCalledExactlyOnceWith("conv-b");
    expect(destination).toMatchObject({ id: "draft-b", revision: "1", held: false });
    expect(store.get("conv-b")).toBe(destination);
    expect(persist).toHaveBeenCalledTimes(1);
  });

  it("does not let a refresh that installed a newer fork revision be rolled back by the older reply", async () => {
    const first = deferred<Draft>();
    const persist = vi.fn(() => first.promise);
    const store = new DraftStore(persist, events);
    store.adopt("conv-b", draft({ id: "draft-b", conversationId: "conv-b", text: "dest text", attachmentIds: [], recipientIds: ["+15550002"], revision: "1" }));
    store.adopt("conv-a", stored());

    const move = store.edit("conv-a", { recipientIds: ["+15550002"] });
    await vi.waitFor(() => expect(persist).toHaveBeenCalledTimes(1));
    const typing = store.edit("conv-a", { text: "newer typing" });
    store.applyAuthoritative(draft({ id: "draft-b", conversationId: "conv-b", text: "refreshed", attachmentIds: [], recipientIds: ["+15550002"], revision: "4" }));
    first.resolve(fork(["+15550002"], { revision: "3" }));

    expect(await move).toMatchObject({ ok: false, reviewRequired: true, key: "conv-b" });
    await typing;
    expect(store.get("conv-b")).toMatchObject({ id: "draft-b", revision: "4", content: { text: "refreshed" } });
    expect(store.retainedTexts("conv-b")).toContain("newer typing");
    await drainMicrotasks();
    expect(persist).toHaveBeenCalledTimes(1);
  });

  it("keeps a newer installed destination when an older reply carries a merge: review, no write", async () => {
    const first = deferred<Draft>();
    const persist = vi.fn(() => first.promise);
    const store = new DraftStore(persist, events);
    store.adopt("conv-b", draft({ id: "draft-b", conversationId: "conv-b", text: "dest text", attachmentIds: [], recipientIds: ["+15550002"], revision: "1" }));
    store.adopt("conv-a", stored());

    const move = store.edit("conv-a", { recipientIds: ["+15550002"] });
    await vi.waitFor(() => expect(persist).toHaveBeenCalledTimes(1));
    const typing = store.edit("conv-a", { text: "newer typing" });
    store.applyAuthoritative(draft({ id: "draft-b", conversationId: "conv-b", text: "refreshed", attachmentIds: [], recipientIds: ["+15550002"], revision: "4" }));
    first.resolve(fork(["+15550002"], { text: "dest text\n\nstored text", revision: "3" }));

    expect(await move).toMatchObject({ ok: false, reviewRequired: true, key: "conv-b" });
    await typing;
    expect(store.get("conv-b")).toMatchObject({ id: "draft-b", revision: "4", content: { text: "refreshed" } });
    expect(store.retainedTexts("conv-b")).toEqual(["newer typing"]);
    await drainMicrotasks();
    expect(persist).toHaveBeenCalledTimes(1);
  });

  it("adopts the move reply first and then applies a later destination event", async () => {
    const persist = vi.fn(async (input: DraftInput) => fork(input.recipientIds));
    const store = new DraftStore(persist, events);
    store.adopt("conv-a", stored());

    expect(await store.edit("conv-a", { recipientIds: ["+15550002"] })).toEqual({ ok: true });
    store.applyAuthoritative(draft({ id: "draft-b", conversationId: "conv-b", text: "event", attachmentIds: ["file-1"], recipientIds: ["+15550002"], revision: "3" }));

    expect(store.get("conv-b")).toMatchObject({ revision: "3", content: { text: "event" } });
    expect(await store.flush("conv-b")).toEqual({ ok: true });
    store.applyAuthoritative(draft({ id: "draft-b", conversationId: "conv-b", text: "older event", attachmentIds: ["file-1"], recipientIds: ["+15550002"], revision: "2" }));
    store.adopt("conv-b", draft({ id: "draft-b", conversationId: "conv-b", text: "older snapshot", attachmentIds: ["file-1"], recipientIds: ["+15550002"], revision: "2" }));
    expect(store.get("conv-b")).toMatchObject({ id: "draft-b", revision: "3", content: { text: "event" } });
    expect(store.saveState("conv-b")).toBe("idle");
  });

  it("uses a newer destination event buffered before first hydration", async () => {
    const first = deferred<Draft>();
    const persist = vi.fn((input: DraftInput) => (persist.mock.calls.length === 1 ? first.promise : Promise.resolve(draft({ ...input, revision: "4" }))));
    const store = new DraftStore(persist, events);
    store.adopt("conv-a", stored());

    const move = store.edit("conv-a", { recipientIds: ["+15550002"] });
    await vi.waitFor(() => expect(persist).toHaveBeenCalledTimes(1));
    store.applyAuthoritative(fork(["+15550002"], { text: "b three", revision: "3" }));
    expect(store.get("conv-b")).toBeUndefined();

    first.resolve(fork(["+15550002"], { text: "stored text", revision: "2" }));
    expect(await move).toMatchObject({ ok: false, reviewRequired: true, key: "conv-b" });
    expect(store.get("conv-b")).toMatchObject({ id: "draft-b", revision: "3", content: { text: "b three" } });

    await store.edit("conv-b", { text: "next" });
    expect(persist).toHaveBeenCalledTimes(2);
    expect(persist.mock.calls[1]?.[0]).toMatchObject({ id: "draft-b", conversationId: "conv-b", text: "next", expectedRevision: "3" });
  });

  it("settles the moved reply on the survivor when forwarding arrives first", async () => {
    const first = deferred<Draft>();
    const rekeyed = vi.fn();
    const persist = vi.fn(() => first.promise);
    const store = new DraftStore(persist, { changed: () => {}, rekeyed });
    store.adopt("conv-b", draft({ id: "draft-b", conversationId: "conv-b", text: "dest text", attachmentIds: [], recipientIds: ["+15550002"], revision: "1" }));
    store.adopt("conv-a", stored());

    const move = store.edit("conv-a", { recipientIds: ["+15550002"] });
    await vi.waitFor(() => expect(persist).toHaveBeenCalledTimes(1));
    store.followMerge("conv-a", "conv-b");
    store.adopt("conv-b", draft({ id: "draft-b", conversationId: "conv-b", text: "dest merged", attachmentIds: [], recipientIds: ["+15550002"], revision: "3" }));
    first.resolve(fork(["+15550002"], { text: "dest text\n\nstored text", revision: "2" }));

    expect(await move).toMatchObject({ ok: false, reviewRequired: true, key: "conv-b" });
    expect(store.get("conv-b")).toMatchObject({ id: "draft-b", revision: "3", content: { text: "dest merged" } });
    expect(store.retainedTexts("conv-b")).toContain("stored text");
    expect(rekeyed.mock.calls.length).toBeLessThanOrEqual(1);
  });

  it("keeps the review path for a moved response to a reordered recipient list", async () => {
    const persist = vi.fn(async (input: DraftInput) => fork(input.recipientIds));
    const store = new DraftStore(persist, events);
    store.adopt("conv-a", draft({ id: "draft-a", conversationId: "conv-a", text: "stored text", attachmentIds: ["file-1"], recipientIds: ["+15550001", "+15550002"], revision: "1" }));

    expect(await store.edit("conv-a", { recipientIds: ["+15550002", "+15550001"] })).toMatchObject({ ok: false, reviewRequired: true });
  });

  it("keeps the review path for a moved response to a reformatted recipient (valid numbers, same canonical set)", async () => {
    const persist = vi.fn(async (input: DraftInput) => fork(input.recipientIds));
    const store = new DraftStore(persist, events);
    store.adopt("conv-a", draft({ id: "draft-a", conversationId: "conv-a", text: "stored text", attachmentIds: ["file-1"], recipientIds: ["+18015551234"], revision: "1" }));

    expect(await store.edit("conv-a", { recipientIds: ["+1 (801) 555-1234"] })).toMatchObject({ ok: false, reviewRequired: true });
  });

  it("keeps the review path for a moved response that did not come from a recipient change", async () => {
    const persist = vi.fn(async () => fork(["+15550001"], { text: "newer" }));
    const store = new DraftStore(persist, events);
    store.adopt("conv-a", stored());

    expect(await store.edit("conv-a", { text: "newer" })).toMatchObject({ ok: false, reviewRequired: true });
  });

  it("keeps the review path for a draft-moved error on a recipient change", async () => {
    const persist = vi.fn(async () => { throw { code: "draft-moved", message: "moved", details: { conversationId: "conv-b" } }; });
    const store = new DraftStore(persist, events, async () => fork(["+15550002"]));
    store.adopt("conv-a", stored());

    expect(await store.edit("conv-a", { recipientIds: ["+15550002"] })).toMatchObject({ ok: false, reviewRequired: true });
  });
});

describe("intent replies and returns", () => {
  afterEach(() => {
    vi.restoreAllMocks();
  });

  it("does not adopt a begin reply whose draft replaced the slot during the call (event first)", async () => {
    const reply = deferred<Draft>();
    const { begin } = stubComposeHost({ begin: () => reply.promise });
    const store = new DraftStore(async (input: DraftInput) => draft(input), events);
    store.adopt("conversation-one", draft({ id: "draft-a", revision: "1", recipientIds: [] }));
    const pending = store.beginComposeIntent("conversation-one", ["alice"]);
    await vi.waitFor(() => expect(begin).toHaveBeenCalled());

    store.applyAuthoritative(draft({ id: "draft-x", revision: "3", recipientIds: ["bob"] }));
    reply.resolve(draft({ id: "draft-a", revision: "2", recipientIds: ["alice"] }));

    expect(await pending).toMatchObject({ ok: false, reviewRequired: true, key: "conversation-one" });
    expect(store.get("conversation-one")).toMatchObject({ id: "draft-x", revision: "3", content: { recipientIds: ["bob"] } });
  });

  it("adopts a begin reply that arrives first, and the later event then takes over", async () => {
    stubComposeHost({ begin: async () => draft({ id: "draft-a", revision: "2", recipientIds: ["alice"] }) });
    const store = new DraftStore(async (input: DraftInput) => draft(input), events);
    store.adopt("conversation-one", draft({ id: "draft-a", revision: "1", recipientIds: [] }));

    expect(await store.beginComposeIntent("conversation-one", ["alice"])).toMatchObject({ ok: true });
    store.applyAuthoritative(draft({ id: "draft-x", revision: "3", recipientIds: ["bob"] }));

    expect(store.get("conversation-one")).toMatchObject({ id: "draft-x", revision: "3", content: { recipientIds: ["bob"] } });
  });

  it("refuses a return before the call when the destination holds unsaved edits", async () => {
    const end = vi.fn(async () => draft({ id: "origin-draft", conversationId: "origin", revision: "2", recipientIds: [] }));
    stubComposeHost({ end });
    const store = new DraftStore(async () => { throw { code: "offline", message: "Offline." }; }, events);
    store.adopt("conversation-one", draft());
    store.adopt("origin", draft({ id: "origin-draft", conversationId: "origin", text: "origin text", recipientIds: [] }));
    void store.edit("origin", { text: "unsaved" });

    expect((await store.endComposeIntent("conversation-one", "origin")).ok).toBe(false);
    expect(end).not.toHaveBeenCalled();
    expect(store.get("origin")?.content.text).toBe("unsaved");
  });

  it("serializes origin typing behind the native return, then saves it against the origin's own base", async () => {
    const endReply = deferred<Draft>();
    const rekeyed = vi.fn();
    const { end } = stubComposeHost({ end: () => endReply.promise });
    const persist = vi.fn(async (input: DraftInput) => {
      if (input.expectedRevision === "1") throw { code: "stale-draft", message: "Draft is stale." };
      return draft({ ...input, revision: "9" });
    });
    const loadDraft = vi.fn(async () => draft({ id: "origin-draft", conversationId: "origin", text: "merged", attachmentIds: ["file-s"], recipientIds: [], revision: "2" }));
    const store = new DraftStore(persist, { changed: () => {}, rekeyed }, loadDraft);
    store.adopt("conversation-one", draft({ text: "stored text", attachmentIds: ["file-s"] }));
    store.adopt("origin", draft({ id: "origin-draft", conversationId: "origin", text: "origin text", recipientIds: [], revision: "1" }));
    const pending = store.endComposeIntent("conversation-one", "origin");
    await vi.waitFor(() => expect(end).toHaveBeenCalledWith(expect.objectContaining({ id: "draft-one", conversationId: "conversation-one", expectedRevision: "1" })));

    const typing = store.edit("origin", { text: "typed" });
    expect(store.get("origin")?.content).toMatchObject({ text: "typed" });
    await drainMicrotasks();
    expect(persist).not.toHaveBeenCalled();

    endReply.resolve(draft({ id: "origin-draft", conversationId: "origin", text: "merged", attachmentIds: ["file-s"], revision: "2", recipientIds: [] }));
    expect(await pending).toMatchObject({ ok: false, reviewRequired: true, key: "origin" });
    await typing;

    expect(rekeyed).toHaveBeenCalledExactlyOnceWith("conversation-one", "origin");
    expect(store.resolve("conversation-one")).toBe("origin");
    expect(persist).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ id: "origin-draft", conversationId: "origin", text: "typed", attachmentIds: ["file-s"], expectedRevision: "1" }));
    expect(loadDraft).toHaveBeenCalledTimes(1);
    expect(store.get("origin")).toMatchObject({ id: "origin-draft", revision: "2", content: { text: "merged" } });
    expect(store.retainedTexts("origin")).toEqual(expect.arrayContaining(["stored text", "typed"]));
  });

  it("does not issue a return after the source changes while the origin flush is waiting", async () => {
    const originSave = deferred<Draft>();
    const { end } = stubComposeHost({ end: async () => draft({ id: "origin-draft", conversationId: "origin", revision: "3", recipientIds: [] }) });
    const persist = vi.fn((input: DraftInput) => (input.conversationId === "origin" ? originSave.promise : Promise.resolve(draft({ ...input, revision: "9" }))));
    const store = new DraftStore(persist, events);
    store.adopt("conversation-one", draft({ text: "stored text" }));
    store.adopt("origin", draft({ id: "origin-draft", conversationId: "origin", text: "origin text", recipientIds: [], revision: "1" }));
    const originTyping = store.edit("origin", { text: "origin edit" });
    await vi.waitFor(() => expect(persist).toHaveBeenCalledTimes(1));

    const pending = store.endComposeIntent("conversation-one", "origin");
    await drainMicrotasks();
    const sourceEdit = store.edit("conversation-one", { text: "changed while waiting" });
    originSave.resolve(draft({ id: "origin-draft", conversationId: "origin", text: "origin edit", revision: "2", recipientIds: [] }));

    expect(await pending).toMatchObject({ ok: false });
    expect(end).not.toHaveBeenCalled();
    await originTyping;
    await sourceEdit;
    expect(store.get("conversation-one")?.content.text).toBe("changed while waiting");
  });

  it("reviews a begin reply that lands on a slot whose sent draft is unconfirmed", async () => {
    const { begin } = stubComposeHost({ begin: async () => draft({ id: "draft-x", revision: "2", recipientIds: ["alice"] }) });
    const store = new DraftStore(async (input: DraftInput) => draft(input), events);
    store.adopt("conversation-one", draft({ id: "draft-a", revision: "1", text: "newer", recipientIds: [] }));
    store.preserveUnconfirmedSend("conversation-one", { text: "sent text", recipientIds: [], attachmentIds: [] }, "1");

    expect(await store.beginComposeIntent("conversation-one", ["alice"])).toMatchObject({ ok: false, reviewRequired: true, key: "conversation-one" });
    expect(begin).toHaveBeenCalledTimes(1);
    expect(store.get("conversation-one")).toMatchObject({ id: "draft-a", revision: "1", content: { text: "newer" } });
  });

  it("adopts a replacement begin identity when no intervening event superseded the reply", async () => {
    stubComposeHost({ begin: async () => draft({ id: "draft-x", revision: "2", recipientIds: ["alice"] }) });
    const store = new DraftStore(async (input: DraftInput) => draft(input), events);
    store.adopt("conversation-one", draft({ id: "draft-a", revision: "1", recipientIds: [] }));

    expect(await store.beginComposeIntent("conversation-one", ["alice"])).toMatchObject({ ok: true });
    expect(store.get("conversation-one")).toMatchObject({ id: "draft-x", revision: "2", content: { recipientIds: ["alice"] } });
  });

  it("does not adopt an end reply whose draft replaced the slot during the call (flag-only end)", async () => {
    const reply = deferred<Draft>();
    const { end } = stubComposeHost({ end: () => reply.promise });
    const store = new DraftStore(async (input: DraftInput) => draft(input), events);
    store.adopt("conversation-one", draft({ id: "draft-a", revision: "1" }));
    const pending = store.endComposeIntent("conversation-one");
    await vi.waitFor(() => expect(end).toHaveBeenCalled());

    store.applyAuthoritative(draft({ id: "draft-x", revision: "3", recipientIds: ["bob"] }));
    reply.resolve(draft({ id: "draft-a", revision: "2" }));

    expect(await pending).toMatchObject({ ok: false, reviewRequired: true, key: "conversation-one" });
    expect(store.get("conversation-one")).toMatchObject({ id: "draft-x", revision: "3", content: { recipientIds: ["bob"] } });
  });

  it("does not mark review on a new session's draft at the same key after a reset", async () => {
    const reply = deferred<Draft>();
    const { begin } = stubComposeHost({ begin: () => reply.promise });
    const store = new DraftStore(async (input: DraftInput) => draft(input), events);
    store.adopt("conversation-one", draft({ id: "draft-a", revision: "1", recipientIds: [] }));
    const pending = store.beginComposeIntent("conversation-one", ["alice"]);
    await vi.waitFor(() => expect(begin).toHaveBeenCalled());

    store.reset();
    store.adopt("conversation-one", draft({ id: "draft-n", revision: "1", recipientIds: [] }));
    reply.resolve(draft({ id: "draft-a", revision: "2", recipientIds: ["alice"] }));

    const outcome = await pending;
    expect(outcome.ok).toBe(false);
    expect(outcome).not.toHaveProperty("reviewRequired");
    expect(store.get("conversation-one")).toMatchObject({ id: "draft-n", revision: "1", content: { recipientIds: [] } });
  });

  it("does not roll a returned origin back past an event already applied there", async () => {
    const endReply = deferred<Draft>();
    const { end } = stubComposeHost({ end: () => endReply.promise });
    const persist = vi.fn(async (input: DraftInput) => draft({ ...input, revision: "9" }));
    const store = new DraftStore(persist, events);
    store.adopt("conversation-one", draft({ text: "stored text" }));
    store.adopt("origin", draft({ id: "origin-draft", conversationId: "origin", text: "origin six", recipientIds: [], revision: "6" }));
    const pending = store.endComposeIntent("conversation-one", "origin");
    await vi.waitFor(() => expect(end).toHaveBeenCalled());

    store.applyAuthoritative(draft({ id: "origin-draft", conversationId: "origin", text: "origin seven", recipientIds: [], revision: "7" }));
    endReply.resolve(draft({ id: "origin-draft", conversationId: "origin", text: "origin six", recipientIds: [], revision: "6" }));

    expect(await pending).toMatchObject({ ok: false, reviewRequired: true });
    expect(store.get("origin")).toMatchObject({ id: "origin-draft", revision: "7", content: { text: "origin seven" } });
    expect(persist).not.toHaveBeenCalled();
  });

  it("keeps a verified replacement origin identity when an older return reply arrives", async () => {
    const endReply = deferred<Draft>();
    const { end } = stubComposeHost({ end: () => endReply.promise });
    const persist = vi.fn(async (input: DraftInput) => draft({ ...input, revision: "9" }));
    const store = new DraftStore(persist, events);
    store.adopt("conversation-one", draft({ text: "stored text" }));
    store.adopt("origin", draft({ id: "origin-draft", conversationId: "origin", text: "origin six", recipientIds: [], revision: "6" }));
    const pending = store.endComposeIntent("conversation-one", "origin");
    await vi.waitFor(() => expect(end).toHaveBeenCalled());

    store.applyAuthoritative(draft({ id: "origin-new", conversationId: "origin", text: "origin new", recipientIds: [], revision: "3" }));
    endReply.resolve(draft({ id: "origin-draft", conversationId: "origin", text: "origin six", recipientIds: [], revision: "6" }));

    expect(await pending).toMatchObject({ ok: false, reviewRequired: true });
    expect(store.get("origin")).toMatchObject({ id: "origin-new", revision: "3", content: { text: "origin new" } });
    expect(persist).not.toHaveBeenCalled();
  });

  it("does not install a return into an origin that started sending during the call", async () => {
    const endReply = deferred<Draft>();
    const rekeyed = vi.fn();
    const { end } = stubComposeHost({ end: () => endReply.promise });
    const store = new DraftStore(async (input: DraftInput) => draft(input), { changed: () => {}, rekeyed });
    store.adopt("conversation-one", draft({ text: "stored text" }));
    store.adopt("origin", draft({ id: "origin-draft", conversationId: "origin", text: "origin text", recipientIds: [], revision: "1" }));
    const origin = store.get("origin");
    const pending = store.endComposeIntent("conversation-one", "origin");
    await vi.waitFor(() => expect(end).toHaveBeenCalled());

    store.hold("origin");
    store.clearForSend("origin");
    endReply.resolve(draft({ id: "origin-new", conversationId: "origin", text: "merged", recipientIds: [], revision: "2" }));

    expect(await pending).toMatchObject({ ok: false, reviewRequired: true });
    expect(store.get("origin")).toBe(origin);
    expect(origin).toMatchObject({ id: "origin-draft", revision: "1", held: true });
    expect(rekeyed).not.toHaveBeenCalledWith("conversation-one", "origin");
  });

  it("refuses a return while the origin has an in-flight write, and a later close succeeds", async () => {
    const originSave = deferred<Draft>();
    const { end } = stubComposeHost({ end: async () => draft({ id: "origin-draft", conversationId: "origin", revision: "3", recipientIds: [] }) });
    const persist = vi.fn((input: DraftInput) => (input.conversationId === "origin" ? originSave.promise : Promise.resolve(draft({ ...input, revision: "9" }))));
    const store = new DraftStore(persist, events);
    store.adopt("conversation-one", draft({ text: "stored text" }));
    store.adopt("origin", draft({ id: "origin-draft", conversationId: "origin", text: "origin text", recipientIds: [], revision: "1" }));
    const typing = store.edit("origin", { text: "typed" });
    await vi.waitFor(() => expect(persist).toHaveBeenCalledTimes(1));

    const refused = store.endComposeIntent("conversation-one", "origin");
    await drainMicrotasks();
    expect(end).not.toHaveBeenCalled();
    originSave.resolve(draft({ id: "origin-draft", conversationId: "origin", text: "typed", revision: "2", recipientIds: [] }));
    await typing;
    expect(await refused).toMatchObject({ ok: false });
    expect(end).not.toHaveBeenCalled();

    expect(await store.endComposeIntent("conversation-one", "origin")).toEqual({ ok: true });
    expect(end).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ id: "draft-one", conversationId: "conversation-one", expectedRevision: "1", returnToConversationId: "origin" }));
  });

  it("does not roll an origin's base back when the return reply is older than an event already applied there and the origin was edited", async () => {
    const endReply = deferred<Draft>();
    const { end } = stubComposeHost({ end: () => endReply.promise });
    const persist = vi.fn(async (input: DraftInput) => draft({ ...input, revision: String(Number(input.expectedRevision) + 1) }));
    const store = new DraftStore(persist, events);
    store.adopt("conversation-one", draft({ text: "stored text" }));
    store.adopt("origin", draft({ id: "origin-draft", conversationId: "origin", text: "origin six", recipientIds: [], revision: "6" }));
    const pending = store.endComposeIntent("conversation-one", "origin");
    await vi.waitFor(() => expect(end).toHaveBeenCalled());

    store.applyAuthoritative(draft({ id: "origin-draft", conversationId: "origin", text: "origin seven", recipientIds: [], revision: "7" }));
    const typing = store.edit("origin", { text: "typed on origin" });
    endReply.resolve(draft({ id: "origin-draft", conversationId: "origin", text: "origin six", recipientIds: [], revision: "6" }));

    expect(await pending).toMatchObject({ ok: false, reviewRequired: true, key: "origin" });
    await typing;
    expect(persist).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ id: "origin-draft", conversationId: "origin", text: "typed on origin", expectedRevision: "7" }));
  });

  it("a committed return whose origin was replaced during the call lands on the origin, with the review on the origin", async () => {
    const endReply = deferred<Draft>();
    const rekeyed = vi.fn();
    const notice = vi.fn();
    const { end } = stubComposeHost({ end: () => endReply.promise });
    const persist = vi.fn(async (input: DraftInput) => draft({ ...input, revision: String(Number(input.expectedRevision) + 1) }));
    const store = new DraftStore(persist, { changed: () => {}, rekeyed, notice });
    store.adopt("conversation-one", draft({ text: "stored text" }));
    store.adopt("origin", draft({ id: "origin-draft", conversationId: "origin", text: "origin text", recipientIds: [], revision: "1" }));
    const pending = store.endComposeIntent("conversation-one", "origin");
    await vi.waitFor(() => expect(end).toHaveBeenCalledWith(expect.objectContaining({ id: "draft-one", conversationId: "conversation-one", expectedRevision: "1" })));

    store.applyAuthoritative(draft({ id: "origin-new", conversationId: "origin", text: "origin new", recipientIds: [], revision: "4" }));
    endReply.resolve(draft({ id: "origin-draft", conversationId: "origin", text: "merged", recipientIds: [], revision: "2" }));
    expect(await pending).toMatchObject({ ok: false, reviewRequired: true, key: "origin" });
    expect(store.resolve("conversation-one")).toBe("origin");
    expect(store.get("origin")).toMatchObject({ id: "origin-new", revision: "4", content: { text: "origin new" } });
    expect(store.retainedTexts("origin")).toContain("stored text");
    expect(rekeyed).toHaveBeenCalledExactlyOnceWith("conversation-one", "origin");
    expect(notice).toHaveBeenCalledWith("origin", "moved");

    store.applyAuthoritative(draft({ id: "draft-one", conversationId: "conversation-one", revision: "1", text: "zombie" }));
    expect(store.get("origin")).toMatchObject({ id: "origin-new", content: { text: "origin new" } });
    await store.edit("origin", { text: "next" });
    expect(persist).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ id: "origin-new", conversationId: "origin", text: "next", expectedRevision: "4" }));
  });

  it("a flush queued behind a flag-only intent command keeps waiting while a return reserves the origin", async () => {
    const flagReply = deferred<Draft>();
    const returnReply = deferred<Draft>();
    const { end } = stubComposeHost({ end: (input: EndInput) => (end.mock.calls.length === 1 && input.id === "origin-draft" ? flagReply.promise : returnReply.promise) });
    const store = new DraftStore(async (input: DraftInput) => draft({ ...input, revision: "9" }), events);
    store.adopt("conversation-one", draft({ text: "stored text" }));
    store.adopt("origin", draft({ id: "origin-draft", conversationId: "origin", text: "origin", recipientIds: [], revision: "1" }));

    const flagOnly = store.endComposeIntent("origin");
    await vi.waitFor(() => expect(end).toHaveBeenCalledTimes(1));
    expect(end).toHaveBeenNthCalledWith(1, expect.objectContaining({ id: "origin-draft", conversationId: "origin", expectedRevision: "1" }));
    let flushed = false;
    const flush = store.flush("origin");
    void flush.then(() => { flushed = true; });
    const ret = store.endComposeIntent("conversation-one", "origin");
    await vi.waitFor(() => expect(end).toHaveBeenCalledTimes(2));

    flagReply.resolve(draft({ id: "origin-draft", conversationId: "origin", text: "origin", recipientIds: [], revision: "1" }));
    expect(await flagOnly).toEqual({ ok: true });
    await drainMicrotasks();
    expect(flushed).toBe(false);

    returnReply.resolve(draft({ id: "origin-draft", conversationId: "origin", text: "merged", recipientIds: [], revision: "3" }));
    expect(await ret).toEqual({ ok: true });
    expect(await flush).toEqual({ ok: true });
    expect(flushed).toBe(true);
    expect(end).toHaveBeenNthCalledWith(2, expect.objectContaining({ id: "draft-one", conversationId: "conversation-one", expectedRevision: "1", returnToConversationId: "origin" }));
  });

  it("a return into an origin created during the call installs the reply when the origin is clean and not newer", async () => {
    const endReply = deferred<Draft>();
    const rekeyed = vi.fn();
    const { end } = stubComposeHost({ end: () => endReply.promise });
    const persist = vi.fn(async (input: DraftInput) => draft({ ...input, revision: String(Number(input.expectedRevision) + 1) }));
    const store = new DraftStore(persist, { changed: () => {}, rekeyed });
    store.adopt("conversation-one", draft({ text: "stored text" }));
    const pending = store.endComposeIntent("conversation-one", "origin");
    await vi.waitFor(() => expect(end).toHaveBeenCalled());

    store.adopt("origin", draft({ id: "origin-draft", conversationId: "origin", text: "origin two", recipientIds: [], revision: "2" }));
    endReply.resolve(draft({ id: "origin-draft", conversationId: "origin", text: "merged", recipientIds: [], revision: "3" }));
    expect(await pending).toEqual({ ok: true });
    expect(rekeyed).toHaveBeenCalledExactlyOnceWith("conversation-one", "origin");
    expect(store.get("origin")).toMatchObject({ id: "origin-draft", revision: "3", content: { text: "merged" } });

    await store.edit("origin", { text: "next" });
    expect(persist).toHaveBeenLastCalledWith(expect.objectContaining({ id: "origin-draft", conversationId: "origin", text: "next", expectedRevision: "3" }));
  });

  it("a return into a clean origin created during the call with another draft keeps that draft and reviews it", async () => {
    const endReply = deferred<Draft>();
    const notice = vi.fn();
    const { end } = stubComposeHost({ end: () => endReply.promise });
    const persist = vi.fn(async (input: DraftInput) => draft({ ...input, revision: String(Number(input.expectedRevision) + 1) }));
    const store = new DraftStore(persist, { changed: () => {}, rekeyed: () => {}, notice });
    store.adopt("conversation-one", draft({ text: "stored text" }));
    const pending = store.endComposeIntent("conversation-one", "origin");
    await vi.waitFor(() => expect(end).toHaveBeenCalled());

    store.adopt("origin", draft({ id: "origin-new", conversationId: "origin", text: "origin new", recipientIds: [], revision: "5" }));
    endReply.resolve(draft({ id: "origin-draft", conversationId: "origin", text: "merged", recipientIds: [], revision: "3" }));
    expect(await pending).toMatchObject({ ok: false, reviewRequired: true, key: "origin" });
    expect(notice).toHaveBeenCalledWith("origin", "moved");
    expect(store.get("origin")).toMatchObject({ id: "origin-new", revision: "5", content: { text: "origin new" } });
    expect(store.retainedTexts("origin")).toContain("stored text");
    expect(persist).not.toHaveBeenCalled();

    await store.edit("origin", { text: "next" });
    expect(persist).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ id: "origin-new", conversationId: "origin", text: "next", expectedRevision: "5" }));
  });

  it("a return into an origin created and typed in during the call keeps the typing and reviews the source copy", async () => {
    const endReply = deferred<Draft>();
    const notice = vi.fn();
    const rekeyed = vi.fn();
    const { end } = stubComposeHost({ end: () => endReply.promise });
    const persist = vi.fn(async (input: DraftInput) => {
      if (input.expectedRevision === "0") throw { code: "stale-draft", message: "Draft is stale." };
      return draft({ ...input, revision: "4" });
    });
    const loadDraft = vi.fn(async () => draft({ id: "origin-draft", conversationId: "origin", text: "merged", recipientIds: [], revision: "3" }));
    const store = new DraftStore(persist, { changed: () => {}, rekeyed, notice }, loadDraft);
    store.adopt("conversation-one", draft({ text: "stored text" }));
    const pending = store.endComposeIntent("conversation-one", "origin");
    await vi.waitFor(() => expect(end).toHaveBeenCalled());

    const typing = store.edit("origin", { text: "typed" });
    await drainMicrotasks();
    expect(persist).not.toHaveBeenCalled();
    endReply.resolve(draft({ id: "origin-draft", conversationId: "origin", text: "merged", recipientIds: [], revision: "3" }));
    expect(await pending).toMatchObject({ ok: false, reviewRequired: true, key: "origin" });
    await typing;
    expect(rekeyed).toHaveBeenCalledExactlyOnceWith("conversation-one", "origin");
    expect(notice).toHaveBeenCalledWith("origin", "moved");
    expect(store.retainedTexts("origin")).toContain("stored text");
    expect(persist).toHaveBeenCalledTimes(2);
    expect(persist).toHaveBeenLastCalledWith(expect.objectContaining({ id: "origin-draft", conversationId: "origin", text: "typed", expectedRevision: "3" }));
  });

  it("a return whose source was folded into a clean origin by a confirmed redirect installs the reply on the survivor", async () => {
    const endReply = deferred<Draft>();
    const { end } = stubComposeHost({ end: () => endReply.promise });
    const persist = vi.fn(async (input: DraftInput) => draft({ ...input, revision: String(Number(input.expectedRevision) + 1) }));
    const store = new DraftStore(persist, events);
    store.adopt("conversation-one", draft({ text: "stored text" }));
    store.adopt("origin", draft({ id: "origin-draft", conversationId: "origin", text: "origin two", recipientIds: [], revision: "2" }));
    const pending = store.endComposeIntent("conversation-one", "origin");
    await vi.waitFor(() => expect(end).toHaveBeenCalled());

    store.followMerge("conversation-one", "origin");
    endReply.resolve(draft({ id: "origin-draft", conversationId: "origin", text: "merged", recipientIds: [], revision: "3" }));
    expect(await pending).toEqual({ ok: true });
    expect(store.get("origin")).toMatchObject({ id: "origin-draft", revision: "3", content: { text: "merged" } });
    expect(store.retainedTexts("origin")).toContain("stored text");

    await store.edit("origin", { text: "next" });
    expect(persist).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ id: "origin-draft", conversationId: "origin", text: "next", expectedRevision: "3" }));
  });

  it("a move into a dirty destination keeps its text, notices once, and reviews until acknowledged", async () => {
    const notice = vi.fn();
    const persist = vi.fn((input: DraftInput) => {
      if (input.conversationId === "conv-a") return Promise.resolve(draft({ id: "draft-b", conversationId: "conv-b", text: "dest text\n\nstored text", attachmentIds: [], recipientIds: ["+15550002"], revision: "2" }));
      if (input.expectedRevision === "1" && persist.mock.calls.length === 1) return Promise.reject({ code: "offline", message: "Offline." });
      if (input.expectedRevision === "1") return Promise.reject({ code: "stale-draft", message: "Draft is stale." });
      return Promise.resolve(draft({ ...input, revision: "3" }));
    });
    const loadDraft = vi.fn(async () => draft({ id: "draft-b", conversationId: "conv-b", text: "dest text\n\nstored text", attachmentIds: [], recipientIds: ["+15550002"], revision: "2" }));
    const store = new DraftStore(persist, { changed: () => {}, rekeyed: () => {}, notice }, loadDraft);
    store.adopt("conv-b", draft({ id: "draft-b", conversationId: "conv-b", text: "dest text", attachmentIds: [], recipientIds: ["+15550002"], revision: "1" }));
    store.adopt("conv-a", draft({ id: "draft-a", conversationId: "conv-a", text: "stored text", attachmentIds: [], recipientIds: ["+15550001"], revision: "1" }));
    await store.edit("conv-b", { text: "dest typed" });

    expect(await store.edit("conv-a", { recipientIds: ["+15550002"] })).toMatchObject({ ok: false, reviewRequired: true });
    expect(notice.mock.calls.filter(([key, event]) => key === "conv-b" && event === "moved")).toHaveLength(1);
    expect(store.get("conv-b")?.content.text).toBe("dest typed");
    expect(store.retainedTexts("conv-b")).toEqual(["stored text"]);

    expect(await store.retry("conv-b")).toEqual({ ok: true });
    expect(persist).toHaveBeenCalledTimes(4);
    expect(persist).toHaveBeenLastCalledWith(expect.objectContaining({ id: "draft-b", conversationId: "conv-b", text: "dest typed", expectedRevision: "2" }));
    expect(await store.flush("conv-b")).toMatchObject({ ok: false, reviewRequired: true });
    store.acknowledgeReview("conv-b");
    expect(await store.flush("conv-b")).toEqual({ ok: true });
  });

  it("a host draft that replaced the identity during a non-move stale catch-up is reviewed as production does (guard)", async () => {
    const persist = vi.fn(async (input: DraftInput) => {
      if (input.expectedRevision === "1") throw { code: "stale-draft", message: "Draft is stale." };
      return draft({ ...input, revision: "3" });
    });
    const loadDraft = vi.fn(async () => draft({ id: "draft-b2", conversationId: "conv-b", text: "host", recipientIds: [], revision: "5" }));
    const store = new DraftStore(persist, events, loadDraft);
    store.adopt("conv-b", draft({ id: "draft-b", conversationId: "conv-b", text: "dest", recipientIds: [], revision: "1" }));

    expect(await store.edit("conv-b", { text: "local" })).toMatchObject({ ok: false, reviewRequired: true });
    expect(loadDraft).toHaveBeenCalledTimes(1);
    expect(persist).toHaveBeenCalledTimes(1);
    expect(store.get("conv-b")).toMatchObject({ id: "draft-b2", revision: "5", content: { text: "host" } });
    expect(store.retainedTexts("conv-b")).toContain("local");
  });

  it("does not issue a return for a source whose draft was replaced while its flush waited", async () => {
    const first = deferred<Draft>();
    const { end } = stubComposeHost({ end: async () => draft({ id: "draft-two", conversationId: "conversation-two", revision: "3", recipientIds: [] }) });
    const persist = vi.fn((input: DraftInput) => (persist.mock.calls.length === 1 ? first.promise : Promise.resolve(draft({ ...input, revision: "9" }))));
    const store = new DraftStore(persist, events);
    store.adopt("conversation-one", draft({ text: "stored text", recipientIds: ["+15550001"] }));
    store.adopt("origin", draft({ id: "origin-draft", conversationId: "origin", text: "origin", recipientIds: [], revision: "2" }));
    const move = store.edit("conversation-one", { recipientIds: ["+15550002"] });
    await vi.waitFor(() => expect(persist).toHaveBeenCalledTimes(1));
    const pending = store.endComposeIntent("conversation-one", "origin");
    await drainMicrotasks();
    // The source's own save settles as a move to another draft: the draft the command named is gone before the flush returns.
    first.resolve(draft({ id: "draft-two", conversationId: "conversation-two", text: "stored text", recipientIds: ["+15550002"], revision: "2" }));
    expect(await move).toEqual({ ok: true });
    expect(await pending).toMatchObject({ ok: false });
    expect(end).not.toHaveBeenCalled();
    expect(store.get("conversation-two")).toMatchObject({ id: "draft-two", conversationId: "conversation-two" });
  });

  it("beginComposeIntent on a reserved origin does not reach the host until the return settles", async () => {
    const endReply = deferred<Draft>();
    const { begin, end } = stubComposeHost({
      end: () => endReply.promise,
      begin: async () => draft({ id: "origin-draft", conversationId: "origin", revision: "3", recipientIds: ["alice"] }),
    });
    const store = new DraftStore(async (input: DraftInput) => draft({ ...input, revision: "9" }), events);
    store.adopt("conversation-one", draft({ text: "stored text" }));
    store.adopt("origin", draft({ id: "origin-draft", conversationId: "origin", text: "origin", recipientIds: [], revision: "2" }));
    const pending = store.endComposeIntent("conversation-one", "origin");
    await vi.waitFor(() => expect(end).toHaveBeenCalledTimes(1));

    const intent = store.beginComposeIntent("origin", ["alice"]);
    await drainMicrotasks();
    expect(begin).not.toHaveBeenCalled();
    endReply.resolve(draft({ id: "origin-draft", conversationId: "origin", text: "stored text", recipientIds: [], revision: "3" }));
    expect(await pending).toEqual({ ok: true });
    expect(await intent).toMatchObject({ ok: false });
    expect(begin).not.toHaveBeenCalled();
    expect(end).toHaveBeenCalledTimes(1);
  });

  it("a flag-only end on a reserved origin does not reach the host until the return settles", async () => {
    const endReply = deferred<Draft>();
    const { end } = stubComposeHost({ end: (input: EndInput) => (end.mock.calls.length === 1 ? endReply.promise : Promise.resolve(draft({ id: input.id, conversationId: input.conversationId, revision: input.expectedRevision }))) });
    const store = new DraftStore(async (input: DraftInput) => draft({ ...input, revision: "9" }), events);
    store.adopt("conversation-one", draft({ text: "stored text" }));
    store.adopt("origin", draft({ id: "origin-draft", conversationId: "origin", text: "origin", recipientIds: [], revision: "2" }));
    const pending = store.endComposeIntent("conversation-one", "origin");
    await vi.waitFor(() => expect(end).toHaveBeenCalledTimes(1));

    const flagOnly = store.endComposeIntent("origin");
    await drainMicrotasks();
    expect(end).toHaveBeenCalledTimes(1);
    endReply.resolve(draft({ id: "origin-draft", conversationId: "origin", text: "stored text", recipientIds: [], revision: "3" }));
    expect(await pending).toEqual({ ok: true });
    expect(await flagOnly).toMatchObject({ ok: false });
    expect(end).toHaveBeenCalledTimes(1);
  });

  it("a flush on a reserved origin does not settle before the return settles", async () => {
    const endReply = deferred<Draft>();
    const { end } = stubComposeHost({ end: () => endReply.promise });
    const store = new DraftStore(async (input: DraftInput) => draft({ ...input, revision: "9" }), events);
    store.adopt("conversation-one", draft({ text: "stored text" }));
    store.adopt("origin", draft({ id: "origin-draft", conversationId: "origin", text: "origin", recipientIds: [], revision: "2" }));
    const pending = store.endComposeIntent("conversation-one", "origin");
    await vi.waitFor(() => expect(end).toHaveBeenCalledTimes(1));

    let flushed = false;
    const sendPreflight = store.flush("origin");
    void sendPreflight.then(() => { flushed = true; });
    await drainMicrotasks();
    expect(flushed).toBe(false);
    endReply.resolve(draft({ id: "origin-draft", conversationId: "origin", text: "stored text", recipientIds: [], revision: "3" }));
    expect(await pending).toEqual({ ok: true });
    expect(await sendPreflight).toEqual({ ok: true });
    expect(end).toHaveBeenCalledTimes(1);
  });

  it("two returns to one origin: the second is refused without reaching the host while the first is pending (guard)", async () => {
    const firstReply = deferred<Draft>();
    const { end } = stubComposeHost({ end: () => firstReply.promise });
    const store = new DraftStore(async input => draft(input), events);
    store.adopt("conversation-one", draft({ id: "draft-one" }));
    store.adopt("conversation-two", draft({ id: "draft-two", conversationId: "conversation-two" }));
    store.adopt("origin", draft({ id: "origin-draft", conversationId: "origin", text: "origin", recipientIds: [] }));
    const first = store.endComposeIntent("conversation-one", "origin");
    await vi.waitFor(() => expect(end).toHaveBeenCalledTimes(1));

    const second = await store.endComposeIntent("conversation-two", "origin");
    expect(second).toMatchObject({ ok: false });
    expect(second).not.toHaveProperty("reviewRequired");
    expect(end).toHaveBeenCalledTimes(1);
    firstReply.resolve(draft({ id: "origin-draft", conversationId: "origin", revision: "2", recipientIds: [] }));
    expect(await first).toEqual({ ok: true });
  });

  it("a reciprocal pair serializes: the second waits for the first to settle, then is refused", async () => {
    const abReply = deferred<Draft>();
    const { end } = stubComposeHost({ end: () => abReply.promise });
    const store = new DraftStore(async input => draft(input), events);
    store.adopt("conv-a", draft({ id: "draft-a", conversationId: "conv-a" }));
    store.adopt("conv-b", draft({ id: "draft-b", conversationId: "conv-b" }));
    const ab = store.endComposeIntent("conv-a", "conv-b");
    await vi.waitFor(() => expect(end).toHaveBeenCalledTimes(1));

    let baSettled = false;
    const ba = store.endComposeIntent("conv-b", "conv-a");
    void ba.then(() => { baSettled = true; });
    await drainMicrotasks();
    expect(baSettled).toBe(false);
    expect(end).toHaveBeenCalledTimes(1);
    abReply.resolve(draft({ id: "draft-b", conversationId: "conv-b", revision: "2", recipientIds: [] }));
    expect(await ab).toEqual({ ok: true });
    expect(await ba).toMatchObject({ ok: false });
    expect(end).toHaveBeenCalledTimes(1);
  });

  it("a return refused because its origin is under review is a plain refusal, not a committed return", async () => {
    const { end } = stubComposeHost({ end: async () => draft({ id: "origin-draft", conversationId: "origin", revision: "3", recipientIds: [] }) });
    const store = new DraftStore(async input => draft({ ...input, revision: "9" }), events);
    store.adopt("conversation-one", draft({ text: "stored text" }));
    store.adopt("origin", draft({ id: "origin-draft", conversationId: "origin", text: "origin", recipientIds: [], revision: "2" }));
    store.reconcileForReview("origin", undefined, []);

    const outcome = await store.endComposeIntent("conversation-one", "origin");
    expect(outcome).toMatchObject({ ok: false });
    expect(outcome).not.toHaveProperty("reviewRequired");
    expect(end).not.toHaveBeenCalled();
  });

  it("a return is refused while a missing-draft recovery is in flight on its origin", async () => {
    const recovery = deferred<Draft>();
    const { end } = stubComposeHost({ end: async () => draft({ id: "origin-draft", conversationId: "origin", revision: "3", recipientIds: [] }) });
    const persist = vi.fn((input: DraftInput) => (input.id === "" ? recovery.promise : Promise.resolve(draft({ ...input, revision: "9" }))));
    const store = new DraftStore(persist, events);
    store.adopt("conversation-one", draft({ text: "stored text" }));
    store.adopt("origin", draft({ id: "origin-draft", conversationId: "origin", text: "origin", recipientIds: [], revision: "2" }));
    store.reconcileForReview("origin", undefined, []);
    const recovered = store.saveAsNew("origin");
    await vi.waitFor(() => expect(persist).toHaveBeenCalledTimes(1));

    const outcome = await store.endComposeIntent("conversation-one", "origin");
    expect(outcome).toMatchObject({ ok: false });
    expect(outcome).not.toHaveProperty("reviewRequired");
    expect(end).not.toHaveBeenCalled();
    recovery.resolve(draft({ id: "origin-recovered", conversationId: "origin", revision: "1", recipientIds: [] }));
    await recovered;
  });

  it("a saveAsNew on a reserved origin waits for the return, which replaces the missing-draft state (guard)", async () => {
    const endReply = deferred<Draft>();
    const { end } = stubComposeHost({ end: () => endReply.promise });
    const persist = vi.fn(async (input: DraftInput) => draft({ ...input, revision: "9" }));
    const store = new DraftStore(persist, events);
    store.adopt("conversation-one", draft({ text: "stored text" }));
    store.adopt("origin", draft({ id: "origin-draft", conversationId: "origin", text: "origin", recipientIds: [], revision: "2" }));
    const pending = store.endComposeIntent("conversation-one", "origin");
    await vi.waitFor(() => expect(end).toHaveBeenCalledTimes(1));

    store.reconcileForReview("origin", undefined, []);
    const recovered = store.saveAsNew("origin");
    await drainMicrotasks();
    expect(persist).not.toHaveBeenCalled();
    endReply.resolve(draft({ id: "origin-draft", conversationId: "origin", text: "stored text", recipientIds: [], revision: "3" }));
    expect(await pending).toEqual({ ok: true });
    await recovered;
    expect(persist).not.toHaveBeenCalledWith(expect.objectContaining({ id: "", expectedRevision: "0" }));
  });

  it("a return folded into a send-owned survivor gets no base and is held for review (guard)", async () => {
    const endReply = deferred<Draft>();
    const { end } = stubComposeHost({ end: () => endReply.promise });
    const persist = vi.fn(async (input: DraftInput) => draft({ ...input, revision: String(Number(input.expectedRevision) + 1) }));
    const store = new DraftStore(persist, events);
    store.adopt("conversation-one", draft({ text: "stored text" }));
    store.adopt("origin", draft({ id: "origin-draft", conversationId: "origin", text: "origin two", recipientIds: [], revision: "2" }));
    const pending = store.endComposeIntent("conversation-one", "origin");
    await vi.waitFor(() => expect(end).toHaveBeenCalledTimes(1));

    store.hold("origin");
    store.followMerge("conversation-one", "origin");
    endReply.resolve(draft({ id: "origin-draft", conversationId: "origin", text: "merged", recipientIds: [], revision: "3" }));
    expect(await pending).toMatchObject({ ok: false, reviewRequired: true, key: "origin" });
    expect(store.get("origin")).toMatchObject({ id: "origin-draft", revision: "2", held: true });
    expect(store.retainedTexts("origin")).toContain("stored text");
    expect(persist).not.toHaveBeenCalled();
  });

  it("keeps an edit made after the host command starts queued until the return settles, then saves it by the ordinary path", async () => {
    const endReply = deferred<Draft>();
    const { end } = stubComposeHost({ end: () => endReply.promise });
    const persist = vi.fn(async (input: DraftInput) => {
      if (input.expectedRevision === "1") throw { code: "stale-draft", message: "Draft is stale." };
      return draft({ ...input, revision: "9" });
    });
    const loadDraft = vi.fn(async () => draft({ id: "origin-draft", conversationId: "origin", text: "merged", recipientIds: [], revision: "3" }));
    const store = new DraftStore(persist, events, loadDraft);
    store.adopt("conversation-one", draft({ text: "stored text" }));
    store.adopt("origin", draft({ id: "origin-draft", conversationId: "origin", text: "origin text", recipientIds: [], revision: "1" }));
    const pending = store.endComposeIntent("conversation-one", "origin");
    await vi.waitFor(() => expect(end).toHaveBeenCalled());
    const typing = store.edit("origin", { text: "typed" });
    await drainMicrotasks();
    expect(persist).not.toHaveBeenCalled();

    endReply.resolve(draft({ id: "origin-draft", conversationId: "origin", text: "merged", recipientIds: [], revision: "3" }));
    expect(await pending).toMatchObject({ ok: false, reviewRequired: true, key: "origin" });
    await typing;
    expect(persist).toHaveBeenCalledTimes(2);
    expect(persist).toHaveBeenLastCalledWith(expect.objectContaining({ id: "origin-draft", conversationId: "origin", text: "typed", expectedRevision: "3" }));
  });

  it("keeps the source, unreported as re-keyed, when a held source cannot fold into a dirty destination", async () => {
    const endReply = deferred<Draft>();
    const rekeyed = vi.fn();
    const { end } = stubComposeHost({ end: () => endReply.promise });
    const persist = vi.fn(async (input: DraftInput) => { if (input.text === "typed") throw { code: "offline", message: "Offline." }; return draft({ ...input, revision: "9" }); });
    const store = new DraftStore(persist, { changed: () => {}, rekeyed });
    store.adopt("conversation-one", draft({ text: "stored text" }));
    store.adopt("origin", draft({ id: "origin-draft", conversationId: "origin", text: "origin text", recipientIds: [], revision: "1" }));
    const pending = store.endComposeIntent("conversation-one", "origin");
    await vi.waitFor(() => expect(end).toHaveBeenCalled());
    // The origin edit waits for the return, so it is not awaited before the held reply is released.
    const typing = store.edit("origin", { text: "typed" });
    store.hold("conversation-one");

    endReply.resolve(draft({ id: "origin-draft", conversationId: "origin", text: "merged", revision: "2", recipientIds: [] }));

    expect(await pending).toMatchObject({ ok: false, reviewRequired: true, key: "conversation-one" });
    expect(rekeyed).not.toHaveBeenCalledWith("conversation-one", "origin");
    expect(store.get("conversation-one")?.held).toBe(true);
    expect(store.get("origin")?.content.text).toBe("typed");
    await typing;
  });
});
