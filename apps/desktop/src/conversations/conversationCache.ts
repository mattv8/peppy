import type { MessageView } from "@peppy/desktop-ui/bridge-contracts";
import type { HydratedPreview } from "../media/previewHydration";

export const MAX_CACHED_CONVERSATIONS = 25;
export const MAX_CACHED_PREVIEWS = 256;

export type CachedConversationWindow = {
  readonly messages: MessageView[];
  readonly hasOlderMessages: boolean;
  readonly historyExhausted?: boolean;
};

function previewCacheKey(messageId: string, attachmentId: string): string {
  return `${messageId}\u0000${attachmentId}`;
}

/**
 * Bounded session-scoped LRU cache for conversation message windows.
 * Switching `sessionKey`, syncing to an empty `sessionKey`, or calling `clear()`
 * purges all cached entries immediately.
 */
export class ConversationWindowCache {
  private sessionKey: string | undefined = undefined;
  private readonly entries = new Map<string, CachedConversationWindow>();

  constructor(private readonly maxEntries: number = MAX_CACHED_CONVERSATIONS) {}

  syncSession(sessionKey: string | undefined): void {
    if (!sessionKey) {
      this.clear();
      return;
    }
    if (this.sessionKey !== sessionKey) {
      this.entries.clear();
      this.sessionKey = sessionKey;
    }
  }

  peek(sessionKey: string, conversationId: string): CachedConversationWindow | undefined {
    if (!sessionKey || !conversationId || this.sessionKey !== sessionKey) return undefined;
    return this.entries.get(conversationId);
  }

  get(sessionKey: string, conversationId: string): CachedConversationWindow | undefined {
    if (!sessionKey) {
      this.clear();
      return undefined;
    }
    if (this.sessionKey !== sessionKey) {
      this.entries.clear();
      this.sessionKey = sessionKey;
      return undefined;
    }
    if (!conversationId) return undefined;
    const existing = this.entries.get(conversationId);
    if (!existing) return undefined;
    this.entries.delete(conversationId);
    this.entries.set(conversationId, existing);
    return existing;
  }

  set(sessionKey: string, conversationId: string, entry: CachedConversationWindow): void {
    if (!sessionKey) {
      this.clear();
      return;
    }
    if (!conversationId) return;
    this.syncSession(sessionKey);
    this.entries.delete(conversationId);
    this.entries.set(conversationId, {
      messages: entry.messages,
      hasOlderMessages: entry.hasOlderMessages,
      historyExhausted: entry.historyExhausted,
    });
    while (this.entries.size > this.maxEntries) {
      const oldestKey = this.entries.keys().next().value;
      if (oldestKey === undefined) break;
      this.entries.delete(oldestKey);
    }
  }

  delete(conversationId: string): boolean {
    return this.entries.delete(conversationId);
  }

  rekey(fromId: string, toId: string): void {
    if (!fromId || !toId || fromId === toId) return;
    const existingFrom = this.entries.get(fromId);
    this.entries.delete(fromId);
    if (existingFrom && !this.entries.has(toId)) {
      this.entries.set(toId, existingFrom);
    }
  }

  clear(): void {
    this.entries.clear();
    this.sessionKey = undefined;
  }

  get size(): number {
    return this.entries.size;
  }
}

/**
 * Bounded session-scoped LRU cache for hydrated native attachment previews,
 * keyed by `${messageId}\u0000${attachmentId}` so `<MessageList>` remounts
 * render `data-state="ready"` synchronously without repeating IPC decoding.
 */
export class HydratedPreviewCache {
  private sessionKey: string | undefined = undefined;
  private scopeGeneration = 0;
  private readonly entries = new Map<string, HydratedPreview>();

  constructor(private readonly maxEntries: number = MAX_CACHED_PREVIEWS) {}

  syncSession(sessionKey: string | undefined): void {
    const nextKey = sessionKey || undefined;
    if (this.sessionKey !== nextKey) {
      this.entries.clear();
      this.sessionKey = nextKey;
      this.scopeGeneration += 1;
    }
  }

  get generation(): number {
    return this.scopeGeneration;
  }

  get(messageId: string, attachmentId: string): HydratedPreview | undefined {
    if (!this.sessionKey || !messageId || !attachmentId) return undefined;
    const key = previewCacheKey(messageId, attachmentId);
    const existing = this.entries.get(key);
    if (!existing) return undefined;
    this.entries.delete(key);
    this.entries.set(key, existing);
    return existing;
  }

  set(preview: HydratedPreview, generation?: number): void {
    if (!this.sessionKey || (generation !== undefined && generation !== this.scopeGeneration)) return;
    const key = previewCacheKey(preview.messageId, preview.attachmentId);
    this.entries.delete(key);
    this.entries.set(key, preview);
    while (this.entries.size > this.maxEntries) {
      const oldestKey = this.entries.keys().next().value;
      if (oldestKey === undefined) break;
      this.entries.delete(oldestKey);
    }
  }

  deleteForMessages(messageIds: Iterable<string>): void {
    const targetIds = new Set(messageIds);
    if (!targetIds.size) return;
    for (const [key, entry] of this.entries) {
      if (targetIds.has(entry.messageId)) this.entries.delete(key);
    }
  }

  clear(): void {
    this.entries.clear();
    this.sessionKey = undefined;
    this.scopeGeneration += 1;
  }

  get size(): number {
    return this.entries.size;
  }
}
