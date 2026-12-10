import "@testing-library/jest-dom/vitest";
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { App } from "./App";
import { bridge, fixtureBridge, type DesktopSnapshot, type MessageView } from "./bridge/bridge";

class TrackingObserver {
  static instances: TrackingObserver[] = [];
  nodes = new Set<Element>();
  constructor(private readonly callback: IntersectionObserverCallback) {
    TrackingObserver.instances.push(this);
  }
  observe = (node: Element) => { this.nodes.add(node); };
  unobserve = (node: Element) => { this.nodes.delete(node); };
  disconnect = () => { this.nodes.clear(); };
  takeRecords = () => [];
  deliver(node: Element) {
    const bounds = { width: 20, height: 20, top: 0, bottom: 20, left: 0, right: 20, x: 0, y: 0, toJSON() {} };
    this.callback(
      [{ target: node, isIntersecting: true, intersectionRatio: 0.75, boundingClientRect: bounds, intersectionRect: bounds } as IntersectionObserverEntry],
      this as unknown as IntersectionObserver,
    );
  }
}

const message = (id: string, body: string, overrides: Partial<MessageView> = {}): MessageView => ({
  id,
  revision: "1",
  sender: "other",
  senderAddress: "+12025550123",
  body,
  timestamp: "1788435180000",
  attachments: [],
  ...overrides,
});

describe("App MessageList memoization", () => {
  let snapshot: DesktopSnapshot;

  beforeEach(async () => {
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
    TrackingObserver.instances = [];
    const values = new Map<string, string>();
    vi.stubGlobal("localStorage", {
      get length() { return values.size; },
      clear: () => values.clear(),
      getItem: (key: string) => values.get(key) ?? null,
      key: (index: number) => [...values.keys()][index] ?? null,
      removeItem: (key: string) => values.delete(key),
      setItem: (key: string, value: string) => values.set(key, value),
    });
    vi.spyOn(document, "hasFocus").mockReturnValue(true);
    vi.stubGlobal("IntersectionObserver", TrackingObserver);
    snapshot = structuredClone(await fixtureBridge.load_state());
    snapshot.encryption.profileFingerprint = "profile-memo-test";
    snapshot.conversations[0].messages = [
      message("target", "plan?", {
        attachments: [{ id: "att-1", name: "photo.jpg", mediaType: "image/jpeg", byteSize: 120, state: "ready", previewUrl: "data:image/jpeg;base64,AA==" }],
      }),
      message("reaction", "Reacted 😆 to “plan?”"),
    ];
    vi.spyOn(bridge, "load_state").mockImplementation(async (conversationId) => ({
      ...structuredClone(snapshot),
      activeConversationId: conversationId ?? snapshot.activeConversationId,
    }));
    vi.spyOn(bridge, "search_local").mockImplementation(fixtureBridge.search_local);
    vi.spyOn(bridge, "load_message_window").mockImplementation(fixtureBridge.load_message_window);
    vi.spyOn(bridge, "subscribe").mockReturnValue(() => undefined);
    vi.spyOn(bridge, "subscribe_lifecycle").mockReturnValue(() => undefined);
    vi.spyOn(bridge, "subscribe_lifecycle_finished").mockReturnValue(() => undefined);
    vi.spyOn(bridge, "set_notification_context").mockResolvedValue();
    vi.spyOn(bridge, "mark_seen").mockResolvedValue();
    Object.defineProperty(Element.prototype, "scrollIntoView", { configurable: true, value: vi.fn() });
  });

  afterEach(() => {
    cleanup();
    vi.useRealTimers();
    vi.restoreAllMocks();
  });

  it("skips restarting MessageList observation while typing, and re-observes on search-read gate release", async () => {
    const frames: FrameRequestCallback[] = [];
    vi.stubGlobal("requestAnimationFrame", (callback: FrameRequestCallback) => {
      frames.push(callback);
      return frames.length;
    });

    vi.mocked(bridge.search_local).mockResolvedValue({
      query: "plan",
      items: [{ kind: "message", conversationId: "conv-aurora", title: "Aurora", messageId: "target", snippet: "plan?", timestamp: "1788435180000" }],
      indexState: "ready",
      hasMore: { conversation: false, message: false, contact: false },
    });
    vi.mocked(bridge.load_message_window).mockResolvedValue({
      conversationId: "conv-aurora",
      messages: snapshot.conversations[0].messages,
      hasOlder: false,
      hasNewer: false,
    });

    render(<App hostKind="browser" />);
    await screen.findByRole("img", { name: /😆 from/ });
    act(() => frames.splice(0).forEach((callback) => callback(0)));

    const chip = () => document.querySelector('[data-reaction-emoji="😆"]')!;
    const observersBeforeTyping = TrackingObserver.instances.length;
    expect(TrackingObserver.instances.some((observer) => observer.nodes.has(chip()))).toBe(true);

    const textarea = document.getElementById("composer-textarea") as HTMLTextAreaElement;
    for (const draft of ["h", "he", "hel", "hell", "hello"]) {
      fireEvent.change(textarea, { target: { value: draft } });
    }
    expect(textarea.value).toBe("hello");
    expect(TrackingObserver.instances.length).toBe(observersBeforeTyping);

    fireEvent.change(screen.getByRole("combobox", { name: "Search Peppy" }), { target: { value: "plan" } });
    fireEvent.click(await screen.findByRole("option", { name: /plan\?/ }));
    await waitFor(() => expect(document.querySelector('[data-search-target="true"]')).toHaveAttribute("data-message-id", "target"));

    const gatedObserver = [...TrackingObserver.instances].reverse().find((observer) => observer.nodes.has(chip()))!;
    const countWhileGated = TrackingObserver.instances.length;
    act(() => gatedObserver.deliver(chip()));
    expect(document.querySelector("[data-reaction-marker]")).toBeNull();

    // Flushing animation frames releases searchReadGate and bumps reactionSeenRevision, causing a fresh observation pass.
    act(() => frames.splice(0).forEach((callback) => callback(0)));
    expect(TrackingObserver.instances.length).toBeGreaterThan(countWhileGated);
    const refreshedObserver = [...TrackingObserver.instances].reverse().find((observer) => observer.nodes.has(chip()))!;
    expect(refreshedObserver).not.toBe(gatedObserver);
    act(() => refreshedObserver.deliver(chip()));
    await waitFor(() => expect(document.querySelector("[data-reaction-marker]")).toBeInTheDocument());
  });
});
