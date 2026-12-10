import { describe, expect, it } from "vitest";
import type { MessageView } from "@peppy/desktop-ui/bridge-contracts";
import type { HydratedPreview } from "../media/previewHydration";
import {
  ConversationWindowCache,
  HydratedPreviewCache,
  MAX_CACHED_CONVERSATIONS,
  MAX_CACHED_PREVIEWS,
} from "./conversationCache";

const makeMessage = (id: string, body = id): MessageView => ({
  id,
  revision: "1",
  sender: "other",
  body,
  timestamp: "1788434460000",
  attachments: [],
});

const makePreview = (messageId: string, attachmentId: string): HydratedPreview => ({
  messageId,
  attachmentId,
  sourceId: `thumb-${attachmentId}`,
  sourceKey: `thumb-${attachmentId}\u0000ready`,
  previewUrl: `blob:${messageId}:${attachmentId}`,
});

describe("ConversationWindowCache", () => {
  it("exposes bounded defaults of 25 conversations and 256 previews", () => {
    expect(MAX_CACHED_CONVERSATIONS).toBe(25);
    expect(MAX_CACHED_PREVIEWS).toBe(256);
  });

  it("stores and retrieves conversation windows within the active sessionKey", () => {
    const cache = new ConversationWindowCache();
    const messages = [makeMessage("m-1"), makeMessage("m-2")];
    cache.set("session-1", "conv-a", { messages, hasOlderMessages: true, historyExhausted: false });

    expect(cache.peek("session-1", "conv-a")).toEqual({
      messages,
      hasOlderMessages: true,
      historyExhausted: false,
    });
    expect(cache.get("session-1", "conv-a")).toEqual({
      messages,
      hasOlderMessages: true,
      historyExhausted: false,
    });
  });

  it("evicts the least-recently-used conversation at MAX_CACHED_CONVERSATIONS and promotes on get", () => {
    const cache = new ConversationWindowCache();
    for (let index = 0; index < MAX_CACHED_CONVERSATIONS; index += 1) {
      cache.set("session-1", `conv-${index}`, {
        messages: [makeMessage(`m-${index}`)],
        hasOlderMessages: false,
      });
    }
    expect(cache.size).toBe(MAX_CACHED_CONVERSATIONS);

    // Promote conv-0 via get; peek on conv-1 must NOT promote conv-1.
    expect(cache.get("session-1", "conv-0")).toBeDefined();
    expect(cache.peek("session-1", "conv-1")).toBeDefined();

    // Adding one more entry evicts conv-1 (oldest unpromoted), keeping conv-0.
    cache.set("session-1", "conv-overflow", {
      messages: [makeMessage("m-overflow")],
      hasOlderMessages: true,
    });

    expect(cache.size).toBe(MAX_CACHED_CONVERSATIONS);
    expect(cache.peek("session-1", "conv-0")).toBeDefined();
    expect(cache.peek("session-1", "conv-1")).toBeUndefined();
    expect(cache.peek("session-1", "conv-overflow")).toBeDefined();
  });

  it("drops all entries immediately when sessionKey changes, becomes empty, or clear() is called", () => {
    const cache = new ConversationWindowCache();
    cache.set("session-1", "conv-a", { messages: [makeMessage("m-a")], hasOlderMessages: false });
    cache.set("session-1", "conv-b", { messages: [makeMessage("m-b")], hasOlderMessages: true });
    expect(cache.size).toBe(2);

    // Reading under a new sessionKey immediately purges the prior session's entries.
    expect(cache.get("session-2", "conv-a")).toBeUndefined();
    expect(cache.size).toBe(0);
    expect(cache.get("session-1", "conv-b")).toBeUndefined();

    cache.set("session-2", "conv-c", { messages: [makeMessage("m-c")], hasOlderMessages: false });
    expect(cache.size).toBe(1);

    // Syncing to an empty sessionKey (locked state) clears everything.
    cache.syncSession("");
    expect(cache.size).toBe(0);

    // Writing with an empty sessionKey is refused.
    cache.set("", "conv-d", { messages: [makeMessage("m-d")], hasOlderMessages: false });
    expect(cache.size).toBe(0);

    cache.set("session-3", "conv-e", { messages: [makeMessage("m-e")], hasOlderMessages: false });
    cache.clear();
    expect(cache.size).toBe(0);
    expect(cache.get("session-3", "conv-e")).toBeUndefined();
  });

  it("deletes a single conversation and rekeys merged conversations without clobbering a survivor", () => {
    const cache = new ConversationWindowCache();
    cache.set("session-1", "draft-conv", { messages: [makeMessage("m-draft")], hasOlderMessages: false });
    cache.set("session-1", "merged-from", { messages: [makeMessage("m-from")], hasOlderMessages: true });
    cache.set("session-1", "existing-survivor", { messages: [makeMessage("m-survivor")], hasOlderMessages: false });

    expect(cache.delete("draft-conv")).toBe(true);
    expect(cache.get("session-1", "draft-conv")).toBeUndefined();

    // Rekeying to an uncached survivor transfers the entry and removes the source.
    cache.rekey("merged-from", "new-survivor");
    expect(cache.get("session-1", "merged-from")).toBeUndefined();
    expect(cache.get("session-1", "new-survivor")?.messages[0]?.id).toBe("m-from");

    // Rekeying into an already-cached survivor removes the source without overwriting the survivor.
    cache.rekey("new-survivor", "existing-survivor");
    expect(cache.get("session-1", "new-survivor")).toBeUndefined();
    expect(cache.get("session-1", "existing-survivor")?.messages[0]?.id).toBe("m-survivor");
  });
});

describe("HydratedPreviewCache", () => {
  it("rejects writes from a previous scope generation", () => {
    const cache = new HydratedPreviewCache();
    cache.syncSession("one");
    const old = cache.generation;
    cache.syncSession("two");
    expect(cache.generation).toBeGreaterThan(old);
    cache.set(makePreview("m", "a"), old);
    expect(cache.get("m", "a")).toBeUndefined();
    cache.set(makePreview("m", "a"), cache.generation);
    expect(cache.get("m", "a")).toBeDefined();
    const current = cache.generation;
    cache.clear();
    expect(cache.generation).toBeGreaterThan(current);
  });
  it("stores, promotes, and evicts previews at MAX_CACHED_PREVIEWS within a session", () => {
    const cache = new HydratedPreviewCache();
    cache.syncSession("session-1");

    for (let index = 0; index < MAX_CACHED_PREVIEWS; index += 1) {
      cache.set(makePreview(`msg-${index}`, `att-${index}`));
    }
    expect(cache.size).toBe(MAX_CACHED_PREVIEWS);

    // Promote msg-0/att-0 so msg-1/att-1 becomes LRU victim.
    expect(cache.get("msg-0", "att-0")?.previewUrl).toBe("blob:msg-0:att-0");

    cache.set(makePreview("msg-extra", "att-extra"));
    expect(cache.size).toBe(MAX_CACHED_PREVIEWS);
    expect(cache.get("msg-0", "att-0")).toBeDefined();
    expect(cache.get("msg-1", "att-1")).toBeUndefined();
    expect(cache.get("msg-extra", "att-extra")?.previewUrl).toBe("blob:msg-extra:att-extra");
  });

  it("purges previews on session change, lock, clear(), and deleted message IDs", () => {
    const cache = new HydratedPreviewCache();
    // Refuses writes when no session is active (locked).
    cache.set(makePreview("msg-locked", "att-locked"));
    expect(cache.size).toBe(0);

    cache.syncSession("session-1");
    cache.set(makePreview("msg-1", "att-1"));
    cache.set(makePreview("msg-1", "att-2"));
    cache.set(makePreview("msg-2", "att-3"));
    expect(cache.size).toBe(3);

    cache.deleteForMessages(["msg-1"]);
    expect(cache.get("msg-1", "att-1")).toBeUndefined();
    expect(cache.get("msg-1", "att-2")).toBeUndefined();
    expect(cache.get("msg-2", "att-3")).toBeDefined();

    // Switching session purges remaining entries.
    cache.syncSession("session-2");
    expect(cache.size).toBe(0);
    expect(cache.get("msg-2", "att-3")).toBeUndefined();

    cache.set(makePreview("msg-3", "att-4"));
    cache.clear();
    expect(cache.size).toBe(0);
  });
});
