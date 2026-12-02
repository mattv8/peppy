import "@testing-library/jest-dom/vitest";
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { App } from "./App";
import { bridge, fixtureBridge, mergeFixtureConversation, type MessageView } from "./bridge/bridge";
import { deferred, openComposerWindow } from "./test-support/appFixtures";
import { createHost, installAppHost } from "./test-support/appHost";

afterEach(() => {
  cleanup();
  window.history.replaceState({}, "", "/");
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

it("blocks sending and hides the old title while a moved draft's conversation loads", async () => {
  const host = createHost();
  host.drafts.set("draft-only", { id: "draft-one", conversationId: "draft-only", text: "Hello", recipientIds: ["+12025550123"], attachmentIds: [], revision: "1", gatewayId: "gw-phone", simId: "sim-1" });
  host.drafts.set("river", { id: "draft-river", conversationId: "river", text: "Destination", recipientIds: ["+12025550123"], attachmentIds: [], revision: "1", gatewayId: "gw-phone", simId: "sim-1" });
  installAppHost(host, {
    lifecycle: () => {}, lifecycleFinished: () => {}, subscribe: () => {}, drafts: () => {},
    lifecycleDispose: () => {}, lifecycleFinishedDispose: () => {}, draftDispose: () => {}, hintListeners: new Set(),
  });
  const refresh = deferred<ReturnType<typeof host.load>>();
  let riverReads = 0;
  vi.mocked(bridge.load_state).mockImplementation(async (id) => {
    if (id === "river" && ++riverReads > 1) return refresh.promise;
    const state = host.load(id);
    return { ...state, conversations: state.conversations.filter(row => row.id === state.activeConversationId) };
  });
  vi.mocked(bridge.save_draft).mockRejectedValueOnce({ code: "draft-moved", message: "moved", details: { conversationId: "river", draftId: "draft-river", currentRevision: "1" } });
  openComposerWindow("draft-only");
  render(<App hostKind="browser" />);
  const input = await screen.findByRole("textbox", { name: "Message" });
  const oldTitle = document.getElementById("desktop-titlebar")!.textContent!;
  expect(oldTitle).toContain("555-0123");
  fireEvent.change(input, { target: { value: "Edited" } });
  await waitFor(() => expect(riverReads).toBeGreaterThan(1), { timeout: 5000 });
  await waitFor(() => expect(input).toHaveValue("Destination"));
  expect(document.getElementById("desktop-titlebar")).not.toHaveTextContent(oldTitle);
  expect(screen.getByRole("button", { name: /send/i })).toBeDisabled();
  expect(bridge.send_draft).not.toHaveBeenCalled();
  const survivor = host.load("river");
  refresh.resolve({ ...survivor, conversations: survivor.conversations.filter(row => row.id === "river") });
  await waitFor(() => expect(document.getElementById("composer-shell")).toHaveTextContent("River"));
  await waitFor(() => expect(screen.getByRole("button", { name: "Send" })).toBeEnabled());
});

class VisibleRows {
  static instances: VisibleRows[] = [];
  nodes = new Set<Element>();
  constructor(private callback: IntersectionObserverCallback) { VisibleRows.instances.push(this); }
  observe = (node: Element) => { this.nodes.add(node); };
  unobserve = (node: Element) => { this.nodes.delete(node); };
  disconnect = () => { this.nodes.clear(); };
  takeRecords = () => [];
  static show(node: Element) {
    const bounds = { width: 20, height: 20, top: 10, bottom: 30, left: 0, right: 20, x: 0, y: 10, toJSON() {} };
    for (const observer of this.instances) if (observer.nodes.has(node))
      observer.callback([{ target: node, isIntersecting: true, intersectionRatio: 1, boundingClientRect: bounds, intersectionRect: bounds } as IntersectionObserverEntry], observer as unknown as IntersectionObserver);
  }
}

it.each([false, true])("renders and refreshes a scoped conversation (head=%s)", async (head) => {
  const base = structuredClone(await fixtureBridge.load_state());
  const id = base.activeConversationId!;
  const conversation = base.conversations.find(row => row.id === id)!;
  const gateway = base.gateways[0];
  const expiresAtMs = String(Date.now() + 60_000);
  const snapshot = {
    ...base,
    mode: "native" as const,
    gateways: [{ ...gateway, simulated: false }],
    conversations: [conversation],
    draft: { id: "scoped-draft", conversationId: id, text: "x".repeat(161), recipientIds: [], attachmentIds: [], revision: "1", gatewayId: gateway.id, simId: gateway.simId },
    rcsStatus: {
      gateways: [{ gatewayId: gateway.id, state: "linked" as const, current: true, available: true, healthy: true, phoneResponsive: true, observedAtMs: "0", capabilityRevision: "1", expiresAtMs }],
      eligibilities: [{ conversationId: id, gatewayId: gateway.id, eligibility: "eligible" as const, observedAtMs: "0", mappingRevision: "1", expiresAtMs }],
    },
  };
  let publish = () => {};
  vi.spyOn(bridge, "load_state").mockImplementation(async () => structuredClone(snapshot));
  vi.spyOn(bridge, "subscribe").mockImplementation(listener => { publish = listener; return () => {}; });
  vi.spyOn(bridge, "subscribe_lifecycle").mockReturnValue(() => {});
  vi.spyOn(bridge, "subscribe_lifecycle_finished").mockReturnValue(() => {});
  vi.spyOn(bridge, "set_notification_context").mockResolvedValue();
  vi.spyOn(bridge, "mark_seen").mockResolvedValue();
  vi.spyOn(document, "hasFocus").mockReturnValue(true);
  VisibleRows.instances = [];
  vi.stubGlobal("IntersectionObserver", VisibleRows);
  openComposerWindow(id, head);
  render(<App hostKind="browser" />);
  await screen.findByRole("textbox", { name: "Message" });
  expect(document.getElementById(head ? "head-panel-header" : "desktop-titlebar")).toHaveTextContent("Aurora Chen");
  expect(document.getElementById("sms-counter")).toBeNull();
  expect(screen.getByRole("button", { name: "Send" })).toBeEnabled();
  const incoming: MessageView = { id: "scoped-incoming", revision: "1", sender: "other", body: "Scoped incoming", timestamp: "1788435180000", attachments: [] };
  conversation.messages.push(incoming);
  await act(async () => { publish(); });
  await screen.findByText("Scoped incoming");
  const row = document.querySelector('[data-message-id="scoped-incoming"]')!;
  act(() => VisibleRows.show(row));
  await waitFor(() => expect(bridge.mark_seen).toHaveBeenCalledWith(["scoped-incoming"]));
});

it.each([false, true])("follows a scoped redirect to the survivor (head=%s)", async (head) => {
  const load = fixtureBridge.load_state;
  let publish = () => {};
  vi.spyOn(bridge, "load_state").mockImplementation(async (id, history, options) => {
    const state = await load(id, history, options);
    return { ...state, conversations: state.conversations.filter(row => row.id === state.activeConversationId) };
  });
  vi.spyOn(bridge, "subscribe").mockImplementation(listener => { publish = listener; return () => {}; });
  vi.spyOn(bridge, "subscribe_lifecycle").mockReturnValue(() => {});
  vi.spyOn(bridge, "subscribe_lifecycle_finished").mockReturnValue(() => {});
  vi.spyOn(bridge, "set_notification_context").mockResolvedValue();
  vi.spyOn(bridge, "mark_seen").mockResolvedValue();
  openComposerWindow("conv-aurora", head);
  render(<App hostKind="browser" />);
  await screen.findByRole("textbox", { name: "Message" });
  const restore = mergeFixtureConversation("conv-aurora", "conv-river");
  try {
    await act(async () => { publish(); });
    await act(async () => { publish(); });
    await waitFor(() => expect(vi.mocked(bridge.load_state).mock.calls.some(([id]) => id === "conv-river")).toBe(true));
    expect(screen.queryByText(/no longer available|is unavailable/)).not.toBeInTheDocument();
  } finally {
    restore();
  }
});
