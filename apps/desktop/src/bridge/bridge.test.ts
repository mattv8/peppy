import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const eventMock = vi.hoisted(() => ({
  handler: undefined as ((event: { payload: unknown }) => void) | undefined,
  windowHandlers: new Map<string, (event: { payload: unknown }) => void>(),
  stop: vi.fn(),
  listen: vi.fn(),
  windowStop: vi.fn(),
  windowListen: vi.fn(),
}));
const invokeMock = vi.hoisted(() => vi.fn());

vi.mock("@tauri-apps/api/core", () => ({ invoke: invokeMock }));

vi.mock("@tauri-apps/api/event", () => ({
  listen: eventMock.listen,
}));

vi.mock("@tauri-apps/api/webviewWindow", () => ({
  getCurrentWebviewWindow: () => ({
    listen: (event: string, handler: (event: { payload: unknown }) => void) =>
      eventMock.windowListen(event, handler),
  }),
}));

import { DIAGNOSTICS_METHOD_NAMES, MISSING_HOST_METHOD_NAMES, fixtureBridge, missingHostBridge, normalizeComputerClaimant, resetFixtureDiagnosticsForTests, tauriBridge } from "./bridge";
import { hasDiagnosticsBridge } from "../settings/useDiagnostics";
import { setFixtureGroupCanChangeNameForTests } from "./fixtureBridge";
import { dismissGroupNameChange, requestGroupNameChange, settleGroupNameChange } from "./fixtureGroupNameChanges";
import type { GroupView } from "@peppy/desktop-ui/bridge-contracts";
import type { PluginActionRequest, PluginSurfaceRequest } from "@peppy/generated/plugins";

describe("missing native host bridge", () => {
  it("preserves fixture method order and excludes diagnostics", () => {
    const expected = Object.keys(fixtureBridge).filter(key => !DIAGNOSTICS_METHOD_NAMES.has(key));
    expect(MISSING_HOST_METHOD_NAMES).toEqual(expected);
    expect(Object.keys(missingHostBridge)).toEqual(expected);
  });

  it("provides no-op subscriptions and rejects other methods", async () => {
    for (const key of ["subscribe", "subscribe_maximize_button_hover", "subscribe_drafts", "subscribe_typing", "subscribe_lifecycle", "subscribe_lifecycle_finished"] as const) {
      const unsubscribe = (missingHostBridge[key] as () => () => void)();
      expect(typeof unsubscribe).toBe("function");
      expect(unsubscribe()).toBeUndefined();
    }
    for (const key of ["load_state", "save_draft"] as const) {
      await expect((missingHostBridge[key] as () => Promise<unknown>)()).rejects.toEqual({
        code: "missing-native-host",
        message: `Native host is required for ${key}.`,
      });
    }
  });
});

describe("compose intent and group member native commands", () => {
  it("wraps command inputs using the native argument contract", async () => {
    invokeMock.mockReset().mockResolvedValue({});
    const begin = { conversationId: "conversation", recipientIds: ["person"] };
    const end = { id: "draft", conversationId: "conversation", expectedRevision: "2" };
    const change = { conversationId: "conversation", action: "add" as const, member: "person" };
    await tauriBridge.begin_compose_intent(begin);
    await tauriBridge.end_compose_intent(end);
    await tauriBridge.request_group_member_change(change);
    await tauriBridge.dismiss_group_member_change("request");
    expect(invokeMock.mock.calls).toEqual([
      ["begin_compose_intent", { input: begin }],
      ["end_compose_intent", { input: end }],
      ["request_group_member_change", { input: change }],
      ["dismiss_group_member_change", { requestId: "request" }],
    ]);
    invokeMock.mockReset();
  });
});

describe("group name and nickname native commands", () => {
  it("wraps group name and nickname commands using the native argument contract", async () => {
    invokeMock.mockReset().mockResolvedValue({});
    const change = { conversationId: "conversation", name: "Sunday crew" };
    await tauriBridge.request_group_name_change(change);
    await tauriBridge.dismiss_group_name_change("request");
    await tauriBridge.set_conversation_nickname("conversation", "Mom");
    await tauriBridge.set_conversation_nickname("conversation", null);
    expect(invokeMock.mock.calls).toEqual([
      ["request_group_name_change", { input: change }],
      ["dismiss_group_name_change", { requestId: "request" }],
      ["set_conversation_nickname", { conversationId: "conversation", nickname: "Mom" }],
      ["set_conversation_nickname", { conversationId: "conversation", nickname: null }],
    ]);
    invokeMock.mockReset();
  });
});

describe("fixture conversation nicknames", () => {
  const conversationId = "conv-group-live";
  const storedConversation = async (id: string) => (await fixtureBridge.load_state()).conversations.find(conversation => conversation.id === id);

  it("normalizes a nickname and never overwrites the conversation name", async () => {
    const { name } = (await storedConversation(conversationId))!;
    await fixtureBridge.set_conversation_nickname(conversationId, "  Mom \u200b  Crew ");
    expect(await storedConversation(conversationId)).toMatchObject({ name, nickname: "Mom Crew" });
    await fixtureBridge.set_conversation_nickname(conversationId, null);
    expect(await storedConversation(conversationId)).not.toHaveProperty("nickname");
    expect((await storedConversation(conversationId))?.name).toBe(name);
  });

  it("clears the nickname when the input is blank", async () => {
    await fixtureBridge.set_conversation_nickname(conversationId, "Mom");
    await fixtureBridge.set_conversation_nickname(conversationId, " \u200b\t ");
    expect(await storedConversation(conversationId)).not.toHaveProperty("nickname");
  });

  it("refuses a nickname over 100 characters and a missing conversation", async () => {
    await expect(fixtureBridge.set_conversation_nickname(conversationId, "x".repeat(101))).rejects.toMatchObject({ code: "invalid-request" });
    await expect(fixtureBridge.set_conversation_nickname("conv-missing", "Mom")).rejects.toMatchObject({ code: "not-found" });
  });
});

describe("fixture group name changes", () => {
  it("refuses a request while the group is not live", async () => {
    await expect(fixtureBridge.request_group_name_change({ conversationId: "conv-group-paused", name: "Sunday crew" })).resolves.toEqual({ accepted: false, reason: "group_unavailable" });
  });

  it("refuses a request when the group may not take a name", async () => {
    setFixtureGroupCanChangeNameForTests("conv-group-unnamed", false);
    await expect(fixtureBridge.request_group_name_change({ conversationId: "conv-group-unnamed", name: "Sunday crew" })).resolves.toEqual({ accepted: false, reason: "group_unavailable" });
  });

  it("refuses an empty or oversized name", async () => {
    setFixtureGroupCanChangeNameForTests("conv-group-unnamed", true);
    await expect(fixtureBridge.request_group_name_change({ conversationId: "conv-group-unnamed", name: " \u200b " })).resolves.toEqual({ accepted: false, reason: "rejected" });
    await expect(fixtureBridge.request_group_name_change({ conversationId: "conv-group-unnamed", name: "x".repeat(101) })).resolves.toEqual({ accepted: false, reason: "rejected" });
  });

  it("accepts a name, then refuses a second request while it is sending and refuses to dismiss it", async () => {
    setFixtureGroupCanChangeNameForTests("conv-group-long-name", true);
    const accepted = await fixtureBridge.request_group_name_change({ conversationId: "conv-group-long-name", name: "Sunday crew" });
    expect(accepted).toMatchObject({ accepted: true });
    if (!accepted.accepted) throw new Error("expected the name change to be accepted");
    await expect(fixtureBridge.request_group_name_change({ conversationId: "conv-group-long-name", name: "Monday crew" })).resolves.toEqual({ accepted: false, reason: "busy" });
    await expect(fixtureBridge.dismiss_group_name_change(accepted.requestId)).rejects.toThrow("request is sending");
  });
});

describe("group name change settlement", () => {
  const liveGroup = (): GroupView => ({
    name: "Weekend crew", members: [], state: "live", memberRevision: "1", canCreate: false, createNeedsConfirmation: false,
    canChangeMembers: false, canChangeName: true, memberChanges: [], memberChangeSettling: false, notices: [],
  });

  it("applies the name on done and clears the request and its unavailable reason", () => {
    const group = liveGroup();
    requestGroupNameChange(group, "  Sunday   crew ", "r-done");
    settleGroupNameChange(group, "r-done", "done");
    expect(group).toMatchObject({ name: "Sunday crew", canChangeName: true });
    expect(group).not.toHaveProperty("nameChange");
    expect(group).not.toHaveProperty("nameChangeUnavailableReason");
  });

  it("keeps a refused request with its reason and restores the permission until dismissed", () => {
    const group = liveGroup();
    requestGroupNameChange(group, "Sunday crew", "r-refused");
    settleGroupNameChange(group, "r-refused", { state: "not_done", reason: "rejected" });
    expect(group).toMatchObject({ canChangeName: true, nameChange: { requestId: "r-refused", state: "not_done", reason: "rejected" } });
    dismissGroupNameChange(group, "r-refused");
    expect(group).not.toHaveProperty("nameChange");
  });

  it("keeps an unknown outcome until dismissed and refuses to dismiss a sending request", () => {
    const group = liveGroup();
    requestGroupNameChange(group, "Sunday crew", "r-unknown");
    expect(() => dismissGroupNameChange(group, "r-unknown")).toThrow("request is sending");
    settleGroupNameChange(group, "r-unknown", "unknown");
    expect(group.nameChange).toMatchObject({ requestId: "r-unknown", state: "unknown" });
    dismissGroupNameChange(group, "r-unknown");
    expect(group).not.toHaveProperty("nameChange");
  });
});

describe("native computer claimant normalization", () => {
  const nativeView = (stage: string, errorCode?: string) => ({ stage, invitationId: "id", qrPayload: null, awaitingOwner: false, state: "consumed" as const, expiresInSeconds: 0, verificationCode: null, errorCode });

  it("normalizes a retained claimant from existing discovery, including finishing diagnostics", async () => {
    invokeMock.mockResolvedValueOnce({ mode: "community", stage: "locked", computerClaimant: nativeView("finishing", "host-state") });
    expect(await tauriBridge.enrollment_discover("https://community.example")).toMatchObject({ computerClaimant: { stage: "computer_finishing", errorCode: "host-state" } });
    expect(invokeMock).toHaveBeenCalledWith("enrollment_discover", { origin: "https://community.example" });
    invokeMock.mockClear();
  });

  it("preserves terminal native errors instead of treating them as expired", () => {
    expect(normalizeComputerClaimant(nativeView("error", "computer_remote_consumed"))).toMatchObject({ stage: "computer_error", errorCode: "computer_remote_consumed" });
    expect(normalizeComputerClaimant(nativeView("unknown"))).toMatchObject({ stage: "computer_error", errorCode: "computer_verification_failed" });
    expect(normalizeComputerClaimant(nativeView("expired"))).toMatchObject({ stage: "computer_expired" });
  });
});

describe("pasted attachment bridge", () => {
  beforeEach(() => invokeMock.mockReset());

  it("sends each pasted image as raw bytes with encoded attachment headers", async () => {
    invokeMock.mockResolvedValue({ id: "attachment-1", name: "café.png", mediaType: "image/png", byteSize: 3, state: "ready" });
    const bytes = new Uint8Array([1, 2, 3]).buffer;

    await expect(tauriBridge.prepare_pasted_attachments([{ bytes, name: "café.png", mediaType: "image/png" }])).resolves.toMatchObject({ views: [{ id: "attachment-1" }], failures: [] });

    expect(invokeMock).toHaveBeenCalledWith("prepare_pasted_attachment", bytes, {
      headers: { "peppy-attachment-name": "caf%C3%A9.png", "peppy-attachment-type": "image/png" },
    });
  });

  it("prepares pasted images sequentially, retains successful views, and falls back for empty names", async () => {
    const first = new Uint8Array([1]).buffer;
    const second = new Uint8Array([2]).buffer;
    invokeMock
      .mockResolvedValueOnce({ id: "attachment-1", name: "first.png", mediaType: "image/png", byteSize: 1, state: "ready" })
      .mockRejectedValueOnce(new Error("disk full"));

    await expect(tauriBridge.prepare_pasted_attachments([
      { bytes: first, name: "first.png", mediaType: "image/png" },
      { bytes: second, name: "", mediaType: "image/png" },
    ])).resolves.toEqual({
      views: [{ id: "attachment-1", name: "first.png", mediaType: "image/png", byteSize: 1, state: "ready" }],
      failures: ["Pasted image: disk full"],
    });

    expect(invokeMock).toHaveBeenNthCalledWith(1, "prepare_pasted_attachment", first, {
      headers: { "peppy-attachment-name": "first.png", "peppy-attachment-type": "image/png" },
    });
    expect(invokeMock).toHaveBeenNthCalledWith(2, "prepare_pasted_attachment", second, {
      headers: { "peppy-attachment-name": "pasted-image", "peppy-attachment-type": "image/png" },
    });
  });

  it("reports a native plain-object rejection reason", async () => {
    invokeMock.mockRejectedValueOnce({ message: "Image is too large" });

    await expect(tauriBridge.prepare_pasted_attachments([
      { bytes: new Uint8Array([1]).buffer, name: "large.png", mediaType: "image/png" },
    ])).resolves.toEqual({ views: [], failures: ["large.png: Image is too large"] });
  });
});

describe("bridge subscriptions", () => {
  beforeEach(() => {
    invokeMock.mockClear();
    eventMock.handler = undefined;
    eventMock.stop.mockReset();
    eventMock.listen.mockReset();
    eventMock.listen.mockImplementation(async (_event: string, handler: (event: { payload: unknown }) => void) => {
      eventMock.handler = handler;
      return eventMock.stop;
    });
    eventMock.windowStop.mockReset();
    eventMock.windowListen.mockReset();
    eventMock.windowListen.mockImplementation(async (event: string, handler: (event: { payload: unknown }) => void) => {
      eventMock.windowHandlers.set(event, handler);
      return eventMock.windowStop;
    });
    eventMock.windowHandlers.clear();
  });

  afterEach(() => vi.useRealTimers());

  it("retries state registration and delivers subsequent events", async () => {
    vi.useFakeTimers();
    eventMock.listen.mockRejectedValueOnce(new Error("listen failed"));
    const listener = vi.fn();
    const dispose = tauriBridge.subscribe(listener);
    await vi.dynamicImportSettled();
    expect(dispose.ready).toBeInstanceOf(Promise);
    await expect(dispose.ready).resolves.toBeUndefined();
    expect(listener).not.toHaveBeenCalled();
    await vi.advanceTimersByTimeAsync(1000);
    expect(listener).toHaveBeenCalledOnce();
    expect(eventMock.listen).toHaveBeenCalledTimes(2);
    expect(eventMock.handler).toEqual(expect.any(Function));
    eventMock.handler?.({ payload: null });
    expect(listener).toHaveBeenCalledTimes(2);
    dispose();
    expect(eventMock.stop).toHaveBeenCalledOnce();
  });

  it("does not invoke the state listener on initial healthy registration before an event arrives", async () => {
    const listener = vi.fn();
    const dispose = tauriBridge.subscribe(listener);
    await vi.waitFor(() => expect(eventMock.listen).toHaveBeenCalledOnce());
    await vi.dynamicImportSettled();
    expect(dispose.ready).toBeInstanceOf(Promise);
    await expect(dispose.ready).resolves.toBeUndefined();
    expect(listener).not.toHaveBeenCalled();
    eventMock.handler?.({ payload: null });
    expect(listener).toHaveBeenCalledOnce();
    dispose();
  });

  it("keeps the registration when the retry catch-up listener throws", async () => {
    vi.useFakeTimers();
    eventMock.listen.mockRejectedValueOnce(new Error("listen failed"));
    const listener = vi.fn().mockImplementationOnce(() => { throw new Error("listener failed"); });
    const dispose = tauriBridge.subscribe(listener);
    await vi.dynamicImportSettled();
    expect(listener).not.toHaveBeenCalled();
    await vi.advanceTimersByTimeAsync(1000);
    expect(listener).toHaveBeenCalledOnce();
    await vi.advanceTimersByTimeAsync(60_000);
    expect(eventMock.listen).toHaveBeenCalledTimes(2);
    eventMock.handler?.({ payload: null });
    expect(listener).toHaveBeenCalledTimes(2);
    dispose();
    expect(eventMock.stop).toHaveBeenCalledOnce();
  });

  it("forwards conversationOnly and metadataOnly options through tauriBridge.load_state", async () => {
    invokeMock.mockResolvedValueOnce({});
    await tauriBridge.load_state("conv-aurora", "message-aurora-1", { conversationOnly: true, metadataOnly: true });
    expect(invokeMock).toHaveBeenCalledWith("load_state", {
      conversationId: "conv-aurora",
      historyFromMessageId: "message-aurora-1",
      metadataOnly: true,
      conversationOnly: true,
    });
  });

  it("scopes fixtureBridge reads to the requested conversation", async () => {
    const scoped = await fixtureBridge.load_state("conv-river", undefined, { conversationOnly: true });
    expect(scoped.activeConversationId).toBe("conv-river");
    expect(scoped.conversations.map((item) => item.id)).toEqual(["conv-river"]);
    expect(scoped.notifications).toEqual([]);
    expect(scoped.contactBooks).toBeUndefined();
    await expect(fixtureBridge.load_state("conv-missing-id", undefined, { conversationOnly: true })).rejects.toMatchObject({
      code: "not-found",
    });
  });

  it("unlistens without catching up when state registration finishes after disposal", async () => {
    let finishRegistration: ((stop: () => void) => void) | undefined;
    eventMock.listen.mockImplementationOnce(() => new Promise(resolve => { finishRegistration = resolve; }));
    const listener = vi.fn();
    const dispose = tauriBridge.subscribe(listener);
    await vi.waitFor(() => expect(eventMock.listen).toHaveBeenCalledOnce());
    dispose();
    finishRegistration?.(eventMock.stop);
    await vi.waitFor(() => expect(eventMock.stop).toHaveBeenCalledOnce());
    expect(listener).not.toHaveBeenCalled();
  });

  it("cancels state registration retries on disposal", async () => {
    vi.useFakeTimers();
    eventMock.listen.mockRejectedValue(new Error("listen failed"));
    const dispose = tauriBridge.subscribe(vi.fn());
    await vi.dynamicImportSettled();
    dispose();
    await vi.advanceTimersByTimeAsync(60_000);
    expect(eventMock.listen).toHaveBeenCalledOnce();
  });

  it("doubles state registration retry delays up to 30 seconds", async () => {
    vi.useFakeTimers();
    eventMock.listen.mockRejectedValue(new Error("listen failed"));
    const dispose = tauriBridge.subscribe(vi.fn());
    await vi.dynamicImportSettled();
    for (const [index, delay] of [1000, 2000, 4000, 8000, 16000, 30000, 30000].entries()) {
      await vi.advanceTimersByTimeAsync(delay - 1);
      expect(eventMock.listen).toHaveBeenCalledTimes(index + 1);
      await vi.advanceTimersByTimeAsync(1);
      expect(eventMock.listen).toHaveBeenCalledTimes(index + 2);
    }
    dispose();
  });

  it("returns a disposer for both missing-host subscriptions", () => {
    expect(missingHostBridge.subscribe(() => undefined)).toEqual(expect.any(Function));
    expect(missingHostBridge.subscribe_lifecycle(() => undefined)).toEqual(expect.any(Function));
    expect(missingHostBridge.subscribe_lifecycle_finished(() => undefined)).toEqual(expect.any(Function));
    expect(missingHostBridge.subscribe_drafts?.(() => undefined)).toEqual(expect.any(Function));
    expect(fixtureBridge.subscribe_drafts?.(() => undefined)).toEqual(expect.any(Function));
  });

  it("uses the current webview listener and rejects malformed draft events", async () => {
    const listener = vi.fn();
    tauriBridge.subscribe_drafts?.(listener);
    await vi.waitFor(() => expect(eventMock.windowHandlers.get("peppy://draft")).toEqual(expect.any(Function)));
    const handler = eventMock.windowHandlers.get("peppy://draft");

    handler?.({ payload: { id: "draft", conversationId: "conversation", text: "text", recipientIds: [], attachmentIds: [], revision: "18446744073709551615" } });
    handler?.({ payload: { id: "draft", conversationId: "conversation", text: "text", recipientIds: [1], attachmentIds: [], revision: "1" } });
    handler?.({ payload: { id: "draft", conversationId: "conversation", text: "text", recipientIds: [], attachmentIds: [], revision: "01" } });

    expect(listener).toHaveBeenCalledOnce();
    expect(listener).toHaveBeenCalledWith({ id: "draft", conversationId: "conversation", text: "text", recipientIds: [], attachmentIds: [], revision: "18446744073709551615" });
  });

  it("rejects malformed lifecycle payloads before invoking the listener", async () => {
    const listener = vi.fn();
    tauriBridge.subscribe_lifecycle(listener);
    await vi.waitFor(() => expect(eventMock.windowHandlers.get("peppy://lifecycle-request")).toEqual(expect.any(Function)));
    const handler = eventMock.windowHandlers.get("peppy://lifecycle-request");

    handler?.({ payload: { id: "request", action: "delete" } });
    handler?.({ payload: { id: 4, action: "quit" } });
    handler?.({ payload: { id: "request", action: "collapse" } });

    expect(listener).toHaveBeenCalledOnce();
    expect(listener).toHaveBeenCalledWith({ id: "request", action: "collapse" });
  });

  it("uses the current webview listener and validates lifecycle completion", async () => {
    const listener = vi.fn();
    tauriBridge.subscribe_lifecycle_finished(listener);
    await vi.waitFor(() => expect(eventMock.windowHandlers.get("peppy://lifecycle-finished")).toEqual(expect.any(Function)));
    const handler = eventMock.windowHandlers.get("peppy://lifecycle-finished");
    handler?.({ payload: { id: "request", ok: "yes" } });
    handler?.({ payload: { id: "request", ok: false } });
    expect(listener).toHaveBeenCalledOnce();
    expect(listener).toHaveBeenCalledWith({ id: "request", ok: false });
  });

  it("forwards maximize button regions and hover events through the current webview", async () => {
    const listener = vi.fn();
    const region = { x: 1, y: 2, width: 46, height: 32 };
    await tauriBridge.set_maximize_button_region(region);
    expect(invokeMock).toHaveBeenCalledWith("set_maximize_button_region", { region });

    tauriBridge.subscribe_maximize_button_hover(listener);
    await vi.waitFor(() => expect(eventMock.windowHandlers.get("peppy://maximize-button-hover")).toEqual(expect.any(Function)));
    const handler = eventMock.windowHandlers.get("peppy://maximize-button-hover");
    handler?.({ payload: "true" });
    handler?.({ payload: true });
    expect(listener).toHaveBeenCalledOnce();
    expect(listener).toHaveBeenCalledWith(true);
    invokeMock.mockClear();
  });

  it("forwards draft conflict and notice actions with native camelCase arguments", async () => {
    invokeMock.mockResolvedValue({ id: "draft-1" });
    await tauriBridge.resolve_draft_conflict({ draftId: "draft-1", keepBranchId: null });
    await tauriBridge.acknowledge_draft_notice("draft-1");
    expect(invokeMock).toHaveBeenNthCalledWith(1, "resolve_draft_conflict", { draftId: "draft-1", keepBranchId: null });
    expect(invokeMock).toHaveBeenNthCalledWith(2, "acknowledge_draft_notice", { draftId: "draft-1" });
    invokeMock.mockClear();
  });

  it("safely disposes when the dynamic listener resolves after unmount", async () => {
    const dispose = tauriBridge.subscribe_lifecycle(() => undefined);
    dispose();
    await vi.waitFor(() => expect(eventMock.windowStop).toHaveBeenCalledOnce());
  });

  it("disposes a draft listener that registers after its caller unmounts", async () => {
    let finishRegistration: ((stop: () => void) => void) | undefined;
    eventMock.windowListen.mockImplementationOnce(() => new Promise((resolve) => {
      finishRegistration = resolve;
    }));
    const dispose = tauriBridge.subscribe_drafts?.(() => undefined);
    await vi.waitFor(() => expect(eventMock.windowListen).toHaveBeenCalledOnce());
    dispose?.();
    finishRegistration?.(eventMock.windowStop);
    await vi.waitFor(() => expect(eventMock.windowStop).toHaveBeenCalledOnce());
  });

  it("resolves draft readiness only after the native window listener is installed", async () => {
    let finishRegistration: ((stop: () => void) => void) | undefined;
    eventMock.windowListen.mockImplementationOnce((event: string, handler: (event: { payload: unknown }) => void) => new Promise((resolve) => {
      eventMock.windowHandlers.set(event, handler);
      finishRegistration = resolve;
    }));
    const subscription = tauriBridge.subscribe_drafts?.(() => undefined);
    let ready = false;
    void subscription?.ready?.then(() => { ready = true; });

    await vi.waitFor(() => expect(eventMock.windowListen).toHaveBeenCalledWith("peppy://draft", expect.any(Function)));
    await Promise.resolve();
    expect(ready).toBe(false);

    finishRegistration?.(eventMock.windowStop);
    await expect(subscription?.ready).resolves.toBeUndefined();
    expect(ready).toBe(true);
    subscription?.();
    expect(eventMock.windowStop).toHaveBeenCalledOnce();
  });

  it("rejects draft readiness when native registration fails without an unhandled rejection", async () => {
    const failure = new Error("listen denied");
    eventMock.windowListen.mockImplementationOnce(async () => { throw failure; });
    const subscription = tauriBridge.subscribe_drafts?.(() => undefined);

    await expect(subscription?.ready).rejects.toBe(failure);
    subscription?.();
    expect(eventMock.windowStop).not.toHaveBeenCalled();
  });

  it("keeps legacy draft callers working when they never await readiness", async () => {
    eventMock.windowListen.mockImplementationOnce(async () => { throw new Error("listen denied"); });
    const unhandled = vi.fn();
    process.on("unhandledRejection", unhandled);
    try {
      const dispose = tauriBridge.subscribe_drafts?.(() => undefined);
      expect(dispose).toEqual(expect.any(Function));
      await new Promise((resolve) => setTimeout(resolve, 0));
      expect(unhandled).not.toHaveBeenCalled();
    } finally {
      process.off("unhandledRejection", unhandled);
    }
  });

  it("unlistens immediately when a draft subscription is disposed before readiness resolves", async () => {
    let finishRegistration: ((stop: () => void) => void) | undefined;
    eventMock.windowListen.mockImplementationOnce(() => new Promise((resolve) => {
      finishRegistration = resolve;
    }));
    const subscription = tauriBridge.subscribe_drafts?.(() => undefined);
    await vi.waitFor(() => expect(eventMock.windowListen).toHaveBeenCalledOnce());
    subscription?.();
    expect(eventMock.windowStop).not.toHaveBeenCalled();

    finishRegistration?.(eventMock.windowStop);
    await expect(subscription?.ready).resolves.toBeUndefined();
    expect(eventMock.windowStop).toHaveBeenCalledOnce();
  });

  it("exposes typing commands with the declared native arguments", async () => {
    await tauriBridge.send_typing?.({ conversationId: "conversation-id", state: "started" });
    await tauriBridge.set_typing_sharing?.({ enabled: false });

    expect(invokeMock).toHaveBeenCalledWith("send_typing", { conversationId: "conversation-id", state: "started" });
    expect(invokeMock).toHaveBeenCalledWith("set_typing_sharing", { enabled: false });
  });

  it("delivers validated typing events and unsubscribes", async () => {
    const listener = vi.fn();
    const subscription = tauriBridge.subscribe_typing?.(listener);
    await subscription?.ready;
    const handler = eventMock.windowHandlers.get("peppy://typing");

    handler?.({ payload: { conversationId: "conversation-id", state: "started", expiresAtMs: "123" } });
    handler?.({ payload: { conversationId: "conversation-id", state: "stopped" } });
    handler?.({ payload: { conversationId: "conversation-id", state: "started", expiresAtMs: 123 } });
    handler?.({ payload: { conversationId: "conversation-id", state: "started", origin: "vault_device" } });

    expect(listener).toHaveBeenCalledTimes(2);
    subscription?.();
    expect(eventMock.windowStop).toHaveBeenCalledOnce();
  });

  it("passes rename arguments to the native command", async () => {
    await tauriBridge.rename_device("device-id", "Phone");
    expect(invokeMock).toHaveBeenCalledWith("rename_device", { deviceId: "device-id", name: "Phone" });
  });

  it("passes lifecycle send failure reasons to the native command", async () => {
    await tauriBridge.acknowledge_lifecycle("request", false, "send");
    expect(invokeMock).toHaveBeenCalledWith("acknowledge_lifecycle", { id: "request", ok: false, reason: "send" });
  });

  it("passes declared arguments to native commands", async () => {
    await tauriBridge.list_devices();
    await tauriBridge.revoke_device("device-id");
    await tauriBridge.request_contact_sync("book-id");
    await tauriBridge.get_contact_sync_request("book-id");
    await tauriBridge.restore_contact("book", "contact");
    await tauriBridge.enrollment_start_over();
    await tauriBridge.enrollment_rotate_phone("shared_secret");
    await tauriBridge.enrollment_cancel_phone();
    await tauriBridge.reveal_vault_secret();
    await tauriBridge.mark_all_read();
    await tauriBridge.set_conversation_pinned("conversation-id", true);
    await tauriBridge.set_conversation_folder("conversation-id", "archived");
    await tauriBridge.request_sender_unblock("conversation-id");
    await tauriBridge.set_conversation_tone("contact:+15555550100", null);
    await tauriBridge.get_history_search();
    await tauriBridge.start_history_search({ operationId: "d2719a52-d647-49ec-bb81-6da2a24e8cc2", query: "must not cross the bridge" } as never);
    await tauriBridge.cancel_history_search({ attemptId: "e2719a52-d647-49ec-bb81-6da2a24e8cc2", query: "must not cross the bridge" } as never);
    await tauriBridge.attachment_retention_status?.();
    await tauriBridge.attachment_retention_state?.("attachment-id");
    await tauriBridge.hosted_delete_account();
    await tauriBridge.startup_status();
    await tauriBridge.set_open_in_background(true);
    await tauriBridge.open_login_items();
    await tauriBridge.purchase_options();
    await tauriBridge.store_products();
    await tauriBridge.store_purchase("product-id");
    await tauriBridge.store_restore();
    await tauriBridge.open_store_subscriptions();
    await tauriBridge.open_play_subscriptions();
    await tauriBridge.billing_summary();
    await tauriBridge.webhooks_list();
    await tauriBridge.webhook_create({ name: null, url: "https://hooks.example.test", events: ["message.received"], filterMode: "all", filter: [], paused: false });
    await tauriBridge.webhook_update("00000000-0000-4000-8000-000000000001", { name: "Updated", url: "https://hooks.example.test", events: ["message.received"], filterMode: "all", filter: [], paused: false });
    await tauriBridge.webhook_delete("00000000-0000-4000-8000-000000000001");
    await tauriBridge.webhook_reveal_secret("00000000-0000-4000-8000-000000000001");
    await tauriBridge.webhook_rotate_secret("00000000-0000-4000-8000-000000000001");
    await tauriBridge.webhook_test("00000000-0000-4000-8000-000000000001");

    expect(invokeMock).toHaveBeenNthCalledWith(1, "list_devices", undefined);
    expect(invokeMock).toHaveBeenNthCalledWith(2, "revoke_device", { deviceId: "device-id" });
    expect(invokeMock).toHaveBeenNthCalledWith(3, "request_contact_sync", { bookId: "book-id" });
    expect(invokeMock).toHaveBeenNthCalledWith(4, "get_contact_sync_request", { bookId: "book-id" });
    expect(invokeMock).toHaveBeenNthCalledWith(5, "restore_contact", { bookId: "book", contactId: "contact" });
    expect(invokeMock).toHaveBeenNthCalledWith(6, "enrollment_start_over", undefined);
    expect(invokeMock).toHaveBeenNthCalledWith(7, "enrollment_rotate_phone", { method: "shared_secret" });
    expect(invokeMock).toHaveBeenNthCalledWith(8, "enrollment_cancel_phone", undefined);
    expect(invokeMock).toHaveBeenNthCalledWith(9, "reveal_vault_secret", undefined);
    expect(invokeMock).toHaveBeenNthCalledWith(10, "mark_all_read", undefined);
    expect(invokeMock).toHaveBeenNthCalledWith(11, "set_conversation_pinned", { conversationId: "conversation-id", pinned: true });
    expect(invokeMock).toHaveBeenNthCalledWith(12, "set_conversation_folder", { conversationId: "conversation-id", folder: "archived" });
    expect(invokeMock).toHaveBeenNthCalledWith(13, "request_sender_unblock", { conversationId: "conversation-id" });
    expect(invokeMock).toHaveBeenNthCalledWith(14, "set_conversation_tone", { seed: "contact:+15555550100", paletteIndex: null });
    expect(invokeMock).toHaveBeenNthCalledWith(15, "get_history_search", undefined);
    expect(invokeMock).toHaveBeenNthCalledWith(16, "start_history_search", { input: { operationId: "d2719a52-d647-49ec-bb81-6da2a24e8cc2" } });
    expect(invokeMock).toHaveBeenNthCalledWith(17, "cancel_history_search", { input: { attemptId: "e2719a52-d647-49ec-bb81-6da2a24e8cc2" } });
    expect(invokeMock).toHaveBeenNthCalledWith(18, "attachment_retention_status", undefined);
    expect(invokeMock).toHaveBeenNthCalledWith(19, "attachment_retention_state", { attachmentId: "attachment-id" });
    expect(invokeMock).toHaveBeenNthCalledWith(20, "hosted_delete_account", undefined);
    expect(invokeMock).toHaveBeenNthCalledWith(21, "startup_status", undefined);
    expect(invokeMock).toHaveBeenNthCalledWith(22, "set_open_in_background", { enabled: true });
    expect(invokeMock).toHaveBeenNthCalledWith(23, "open_login_items", undefined);
    expect(invokeMock).toHaveBeenNthCalledWith(24, "purchase_options", undefined);
    expect(invokeMock).toHaveBeenNthCalledWith(25, "store_products", undefined);
    expect(invokeMock).toHaveBeenNthCalledWith(26, "store_purchase", { productId: "product-id" });
    expect(invokeMock).toHaveBeenNthCalledWith(27, "store_restore", undefined);
    expect(invokeMock).toHaveBeenNthCalledWith(28, "open_store_subscriptions", undefined);
    expect(invokeMock).toHaveBeenNthCalledWith(29, "open_play_subscriptions", undefined);
    expect(invokeMock).toHaveBeenNthCalledWith(30, "billing_summary", undefined);
    expect(invokeMock).toHaveBeenNthCalledWith(31, "webhooks_list", undefined);
    expect(invokeMock).toHaveBeenNthCalledWith(32, "webhook_create", { input: { name: null, url: "https://hooks.example.test", events: ["message.received"], filterMode: "all", filter: [], paused: false } });
    expect(invokeMock).toHaveBeenNthCalledWith(33, "webhook_update", { id: "00000000-0000-4000-8000-000000000001", input: { name: "Updated", url: "https://hooks.example.test", events: ["message.received"], filterMode: "all", filter: [], paused: false } });
    expect(invokeMock).toHaveBeenNthCalledWith(34, "webhook_delete", { id: "00000000-0000-4000-8000-000000000001" });
    expect(invokeMock).toHaveBeenNthCalledWith(35, "webhook_reveal_secret", { id: "00000000-0000-4000-8000-000000000001" });
    expect(invokeMock).toHaveBeenNthCalledWith(36, "webhook_rotate_secret", { id: "00000000-0000-4000-8000-000000000001" });
    expect(invokeMock).toHaveBeenNthCalledWith(37, "webhook_test", { id: "00000000-0000-4000-8000-000000000001" });
  });

  it("sends contact book lookup and name pin commands with their arguments", async () => {
    await tauriBridge.set_contact_book_lookup("book-id", false);
    await tauriBridge.list_contact_name_candidates("+12025550123", "device-id");
    await tauriBridge.set_contact_name_pin("+12025550123", "book-id", "contact-id", "device-id");
    await tauriBridge.clear_contact_name_pin("+12025550123");
    await tauriBridge.delete_contact_book("book-id");

    expect(invokeMock).toHaveBeenCalledWith("delete_contact_book", { bookId: "book-id" });
    expect(invokeMock).toHaveBeenCalledWith("set_contact_book_lookup", { bookId: "book-id", enabled: false });
    expect(invokeMock).toHaveBeenCalledWith("list_contact_name_candidates", { address: "+12025550123", sourceDeviceId: "device-id" });
    expect(invokeMock).toHaveBeenCalledWith("set_contact_name_pin", { address: "+12025550123", sourceDeviceId: "device-id", bookId: "book-id", contactId: "contact-id" });
    expect(invokeMock).toHaveBeenCalledWith("clear_contact_name_pin", { address: "+12025550123", sourceDeviceId: undefined });
  });

  it("opens a media viewer with its conversation, attachment, and message", async () => {
    await tauriBridge.open_media_viewer?.("conversation-id", "attachment-id", "message-id");

    expect(invokeMock).toHaveBeenCalledWith("open_media_viewer", {
      conversationId: "conversation-id",
      attachmentId: "attachment-id",
      messageId: "message-id",
    });
  });
});

describe("fixture draft saves", () => {
  let fixtureBridge: (typeof import("./bridge"))["fixtureBridge"];

  beforeEach(async () => {
    vi.resetModules();
    ({ fixtureBridge } = await import("./bridge"));
  });

  it("keeps fixture webhook secrets consistent across create, reveal, and rotation", async () => {
    const created = await fixtureBridge.webhook_create({
      name: "Fixture webhook",
      url: "https://hooks.example.test/fixture",
      events: ["message.received"],
      filterMode: "all",
      filter: [],
      paused: false,
    });

    expect(await fixtureBridge.webhook_reveal_secret(created.webhook.id)).toEqual({ id: created.webhook.id, secret: created.secret });
    const firstRotation = await fixtureBridge.webhook_rotate_secret(created.webhook.id);
    expect(await fixtureBridge.webhook_reveal_secret(created.webhook.id)).toEqual(firstRotation);
    const secondRotation = await fixtureBridge.webhook_rotate_secret(created.webhook.id);
    expect(secondRotation.secret).not.toBe(firstRotation.secret);
    expect(await fixtureBridge.webhook_reveal_secret(created.webhook.id)).toEqual(secondRotation);
  });

  it("marks every fixture conversation unread count once", async () => {
    // Aurora Chen 2, Ana Ruiz 2 and Weekend plans 5 are unread in the default fixture.
    expect(await fixtureBridge.mark_all_read()).toBe("9");
    expect(await fixtureBridge.mark_all_read()).toBe("0");
    const state = await fixtureBridge.load_state();
    expect(state.conversations.every(conversation => conversation.unread === 0)).toBe(true);
  });

  it("updates only an established fixture conversation pin state", async () => {
    await fixtureBridge.set_conversation_pinned("conv-aurora", true);

    expect((await fixtureBridge.load_state()).conversations.find(conversation => conversation.id === "conv-aurora")?.pinned).toBe(true);
    await expect(fixtureBridge.set_conversation_pinned("missing", true)).rejects.toMatchObject({ code: "not-found" });
  });

  it("updates only an established fixture conversation folder and keeps its pin state", async () => {
    const before = (await fixtureBridge.load_state()).conversations.find(conversation => conversation.id === "conv-aurora");
    await fixtureBridge.set_conversation_folder("conv-aurora", "spam");

    const after = (await fixtureBridge.load_state()).conversations.find(conversation => conversation.id === "conv-aurora");
    expect(after?.folder).toBe("spam");
    expect(after?.pinned).toBe(before?.pinned);
    await expect(fixtureBridge.set_conversation_folder("missing", "archived")).rejects.toMatchObject({ code: "not-found" });
  });

  it("requests a fixture sender unblock for an established conversation", async () => {
    await fixtureBridge.request_sender_unblock("conv-aurora");
    expect((await fixtureBridge.load_state()).conversations.find(conversation => conversation.id === "conv-aurora")?.unblock).toBe("pending");
    await expect(fixtureBridge.request_sender_unblock("missing")).rejects.toMatchObject({ code: "not-found" });
  });

  it("persists fixture tone overrides and clears them with automatic", async () => {
    await fixtureBridge.set_conversation_tone("contact:+15555550100", 60);
    expect((await fixtureBridge.load_state()).toneOverrides).toEqual({ "contact:+15555550100": 60 });

    await fixtureBridge.set_conversation_tone("contact:+15555550100", null);
    expect((await fixtureBridge.load_state()).toneOverrides).toEqual({});
  });

  it("sends cursor page requests with the book and request arguments", async () => {
    const request = { cursor: "cursor-token", through: "contact-id", sort: { key: "given" as const, direction: "desc" as const } };
    await tauriBridge.list_contacts_page("book-id", request);

    expect(invokeMock).toHaveBeenCalledWith("list_contacts_page", { bookId: "book-id", request });
  });

  it("pages fixture contacts in list order and resumes from an opaque cursor", async () => {
    const listed = await fixtureBridge.list_contacts("book-pixel8", "", 0);
    const first = await fixtureBridge.list_contacts_page("book-pixel8", {});
    expect(first.contacts).toEqual(listed);
    expect(first.total).toBeGreaterThan(listed.length);
    expect(first.nextCursor).toBe(btoa("fixture-offset:200"));

    const resumed = await fixtureBridge.list_contacts_page("book-pixel8", { cursor: btoa("fixture-offset:1") });
    expect(resumed.contacts).toEqual(await fixtureBridge.list_contacts("book-pixel8", "", 1));
    expect(resumed.total).toBe(first.total);

    const tail = await fixtureBridge.list_contacts_page("book-pixel8", { cursor: btoa("fixture-offset:400") });
    expect(tail.contacts).toHaveLength(first.total - 400);
    expect(tail).not.toHaveProperty("nextCursor");

    const givenDesc = { key: "given" as const, direction: "desc" as const };
    expect((await fixtureBridge.list_contacts_page("book-pixel8", { sort: givenDesc })).contacts).toEqual(await fixtureBridge.list_contacts("book-pixel8", "", 0, givenDesc));
  });

  it("deletes a retired fixture book whose phone remains on the account", async () => {
    const book = (await fixtureBridge.list_contact_books()).find(item => item.id === "book-iphone-retired")!;
    expect(book).toBeDefined();
    expect(book.state).toBe("retired");
    expect(book.sourceRevoked).toBeFalsy();
    expect(book.contactCount).toBe(12);
    expect(await fixtureBridge.list_contacts(book.id, "", 0)).toHaveLength(book.contactCount);
    expect((await fixtureBridge.list_devices()).devices.find(device => device.id === book.ownerDeviceId)).toMatchObject({ name: "iPhone", revoked: false });
    await expect(fixtureBridge.delete_contact_book(book.id)).resolves.toEqual({ bookId: book.id, contacts: book.contactCount });
  });

  it("deletes a removed phone's fixture book, for every device, and reports its contact count", async () => {
    await expect(fixtureBridge.delete_contact_book("book-pixel8")).rejects.toMatchObject({ code: "contact-book-not-deletable" });
    await expect(fixtureBridge.delete_contact_book("missing")).rejects.toMatchObject({ code: "contact-book-not-deletable" });

    const removed = (await fixtureBridge.list_contact_books()).find(book => book.sourceRevoked)!;
    await expect(fixtureBridge.delete_contact_book(removed.id)).resolves.toEqual({ bookId: removed.id, contacts: removed.contactCount });
    expect((await fixtureBridge.list_contact_books()).some(book => book.id === removed.id)).toBe(false);
  });

  it("refuses fixture deletion with the host's offline and sync-not-current codes, leaving the book in place", async () => {
    // This describe resets modules, so the gate setter must come from the same module instance as fixtureBridge.
    const { setFixtureContactDeleteGateForTests } = await import("./bridge");
    const removed = (await fixtureBridge.list_contact_books()).find(book => book.sourceRevoked)!;
    try {
      setFixtureContactDeleteGateForTests("offline");
      await expect(fixtureBridge.delete_contact_book(removed.id)).rejects.toMatchObject({ code: "offline", message: "Connect to the server to delete this book for all devices." });
      setFixtureContactDeleteGateForTests("sync-not-current");
      await expect(fixtureBridge.delete_contact_book(removed.id)).rejects.toMatchObject({ code: "sync-not-current", message: "Finish syncing to delete this book for all devices." });
    } finally {
      setFixtureContactDeleteGateForTests("ready");
    }
    expect((await fixtureBridge.list_contact_books()).some(book => book.id === removed.id)).toBe(true);
    await expect(fixtureBridge.delete_contact_book(removed.id)).resolves.toEqual({ bookId: removed.id, contacts: removed.contactCount });
  });

  it("returns fixture contacts through a requested contact, and reports whether it was found", async () => {
    const listed = await fixtureBridge.list_contacts("book-pixel8", "", 0);
    const first = await fixtureBridge.list_contacts_page("book-pixel8", {});
    expect(await fixtureBridge.list_contacts_page("book-pixel8", { through: listed[4].id })).toEqual({ contacts: listed, total: first.total, nextCursor: btoa("fixture-offset:200"), throughFound: true });
    expect(await fixtureBridge.list_contacts_page("book-pixel8", { through: "contact-missing" })).toEqual({ contacts: listed, total: first.total, nextCursor: btoa("fixture-offset:200"), throughFound: false });
    const all = [...listed, ...await fixtureBridge.list_contacts("book-pixel8", "", 200), ...await fixtureBridge.list_contacts("book-pixel8", "", 400)];
    const deep = await fixtureBridge.list_contacts_page("book-pixel8", { through: all[300].id });
    expect(deep.contacts).toEqual(all.slice(0, 301));
    expect(deep.throughFound).toBe(true);
    expect(deep.nextCursor).toBe(btoa("fixture-offset:301"));
  });

  it("fills fixture contact search hits with phones and match context when the name did not match", async () => {
    const page = await fixtureBridge.search_local({ query: "2025550124", kind: "contact" } as never);
    expect(page.items).toEqual([{ kind: "contact", bookId: "book-pixel8", contactId: "contact-river", title: "River Park", subtitle: "+12025550124", phones: ["+12025550124"], phoneCount: 1, bookLabel: "Android phone", matchField: "Phone", matchSnippet: "+12025550124" }]);
  });

  it("hides a fixture book from names until restored, and honors a pin only for a current candidate", async () => {
    await fixtureBridge.set_contact_book_lookup("book-pixel8", false);
    expect((await fixtureBridge.list_contact_books()).find(book => book.id === "book-pixel8")?.lookupExcluded).toBe(true);
    expect((await fixtureBridge.list_contact_name_candidates("+12025550123")).candidates).toEqual([]);

    await fixtureBridge.set_contact_book_lookup("book-pixel8", true);
    await fixtureBridge.set_contact_name_pin("+12025550123", "book-pixel8", "contact-aurora");
    expect(await fixtureBridge.list_contact_name_candidates("+12025550123")).toEqual({
      candidates: [{ bookId: "book-pixel8", contactId: "contact-aurora", displayName: "Aurora Chen" }],
      pinned: { bookId: "book-pixel8", contactId: "contact-aurora" },
      moreIndexing: false,
    });

    await fixtureBridge.clear_contact_name_pin("+12025550123");
    expect((await fixtureBridge.list_contact_name_candidates("+12025550123")).pinned).toBeNull();
    await expect(fixtureBridge.set_contact_name_pin("+12025550123", "book-pixel8", "contact-missing")).rejects.toMatchObject({ code: "not-found" });
    await expect(fixtureBridge.set_contact_book_lookup("missing", false)).rejects.toMatchObject({ code: "not-found" });
  });

  it("reuses one blank draft without overwriting its content", async () => {
    const blank = await fixtureBridge.save_draft({ id: "", conversationId: "", text: "", recipientIds: [], attachmentIds: [], expectedRevision: "0" });
    const filled = await fixtureBridge.save_draft({ id: blank.id, conversationId: blank.conversationId, text: "Keep this", recipientIds: [], attachmentIds: [], expectedRevision: blank.revision });
    const reopened = await fixtureBridge.save_draft({ id: "", conversationId: "", text: "", recipientIds: [], attachmentIds: [], expectedRevision: "0" });

    expect(reopened).toMatchObject({ id: filled.id, text: "Keep this", revision: filled.revision });
    await expect(fixtureBridge.save_draft({ id: "", conversationId: "", text: "Discard this", recipientIds: [], attachmentIds: [], expectedRevision: "0" })).rejects.toMatchObject({
      code: "draft-moved",
      details: { conversationId: filled.conversationId, draftId: filled.id, currentRevision: filled.revision },
    });
  });

  it("does not reuse a reply draft as a new blank draft", async () => {
    const reply = await fixtureBridge.save_draft({ id: "", conversationId: "conv-aurora", text: "Reply", recipientIds: [], attachmentIds: [], expectedRevision: "0" });
    const blank = await fixtureBridge.save_draft({ id: "", conversationId: "", text: "", recipientIds: [], attachmentIds: [], expectedRevision: "0" });

    expect(blank.conversationId).not.toBe(reply.conversationId);
    expect((await fixtureBridge.load_state(blank.conversationId)).draft).toMatchObject({ id: blank.id, text: "" });
  });

  it("reuses a draft-only recipient set and stores the submitted normalized vector", async () => {
    const original = await fixtureBridge.save_draft({ id: "", conversationId: "", text: "", recipientIds: ["+12025550181", "+12025550180"], attachmentIds: [], expectedRevision: "0" });
    const reused = await fixtureBridge.save_draft({ id: "", conversationId: "", text: "", recipientIds: ["(202) 555-0180", "+12025550181"], attachmentIds: [], expectedRevision: "0" });
    const state = await fixtureBridge.load_state();

    expect(reused).toMatchObject({ id: original.id, recipientIds: ["2025550180", "+12025550181"], revision: String(Number(original.revision) + 1) });
    expect(state.conversations.filter((conversation) => conversation.id === original.conversationId)).toHaveLength(1);
    await expect(fixtureBridge.save_draft({ id: "", conversationId: "", text: "Conflicting", recipientIds: ["+12025550180", "+12025550181"], attachmentIds: [], expectedRevision: "0" })).rejects.toMatchObject({
      code: "draft-moved",
      details: { conversationId: original.conversationId, draftId: original.id, currentRevision: reused.revision },
    });
  });

  it("adopts canonical history recipients and merges an existing target draft", async () => {
    const target = await fixtureBridge.save_draft({ id: "", conversationId: "conv-aurora", text: "Existing target", recipientIds: ["+12025550123"], attachmentIds: ["target-file"], expectedRevision: "0" });
    const blank = await fixtureBridge.save_draft({ id: "", conversationId: "", text: "", recipientIds: [], attachmentIds: [], expectedRevision: "0" });
    const saved = await fixtureBridge.save_draft({ id: blank.id, conversationId: blank.conversationId, text: "Local text", recipientIds: ["(202) 555-0123"], attachmentIds: ["local-file"], expectedRevision: blank.revision });

    expect(saved).toMatchObject({ id: target.id, conversationId: "conv-aurora", recipientIds: ["2025550123"], text: "Existing target\n\nLocal text", attachmentIds: ["target-file", "local-file"], revision: String(Number(target.revision) + 1) });
  });

  it("keeps a flag-off reply on its conversation even when recipients match another draft", async () => {
    const candidate = await fixtureBridge.save_draft({ id: "", conversationId: "", text: "candidate", recipientIds: ["+12025550941", "+12025550942"], attachmentIds: [], expectedRevision: "0" });
    const reply = await fixtureBridge.save_draft({ id: "", conversationId: "conv-aurora", text: "reply", recipientIds: [], attachmentIds: [], expectedRevision: "0" });
    const changed = await fixtureBridge.save_draft({ id: reply.id, conversationId: "conv-aurora", text: "reply", recipientIds: ["+12025550942", "+12025550941"], attachmentIds: [], expectedRevision: reply.revision });

    expect(changed).toMatchObject({ id: reply.id, conversationId: "conv-aurora", revision: String(Number(reply.revision) + 1) });
    expect((await fixtureBridge.load_state(candidate.conversationId)).draft).toMatchObject({ id: candidate.id, text: "candidate" });
  });

  it("does not redirect the first save explicitly addressed to a conversation", async () => {
    const candidate = await fixtureBridge.save_draft({ id: "", conversationId: "", text: "candidate", recipientIds: ["+12025550961"], attachmentIds: [], expectedRevision: "0" });
    const first = await fixtureBridge.save_draft({ id: "", conversationId: "conv-aurora", text: "first", recipientIds: ["+12025550961"], attachmentIds: [], expectedRevision: "0" });

    expect(first).toMatchObject({ conversationId: "conv-aurora", text: "first", recipientIds: ["+12025550961"] });
    expect((await fixtureBridge.load_state(candidate.conversationId)).draft).toMatchObject({ id: candidate.id, text: "candidate" });
  });

  it("forks a marked history draft at source revision plus one, then merges it into a lower-revision draft at that draft's revision plus one", async () => {
    const origin = await fixtureBridge.begin_compose_intent({ conversationId: "conv-aurora", recipientIds: ["+12025550931"] });
    let source = origin;
    for (const text of ["one", "two", "three"]) {
      source = await fixtureBridge.save_draft({ id: source.id, conversationId: "conv-aurora", text, recipientIds: ["+12025550931"], attachmentIds: [], expectedRevision: source.revision });
    }
    const fork = await fixtureBridge.save_draft({ id: source.id, conversationId: "conv-aurora", text: "same", recipientIds: ["+12025550932"], attachmentIds: [], expectedRevision: source.revision });
    expect(fork).toMatchObject({ recipientIds: ["+12025550932"], revision: String(Number(source.revision) + 1) });
    expect(fork.conversationId).not.toBe("conv-aurora");

    const lower = await fixtureBridge.save_draft({ id: "", conversationId: "", text: "same", recipientIds: ["+12025550933"], attachmentIds: [], expectedRevision: "0" });
    const merged = await fixtureBridge.save_draft({ id: fork.id, conversationId: fork.conversationId, text: "same", recipientIds: ["+12025550933"], attachmentIds: [], expectedRevision: fork.revision });
    expect(merged).toMatchObject({ id: lower.id, conversationId: lower.conversationId, revision: String(Number(lower.revision) + 1), text: "same\n\nsame" });
    await expect(fixtureBridge.save_draft({ id: fork.id, conversationId: fork.conversationId, text: "late", recipientIds: [], attachmentIds: [], expectedRevision: fork.revision })).rejects.toMatchObject({
      code: "draft-moved",
      details: { draftId: lower.id, conversationId: lower.conversationId, currentRevision: merged.revision },
    });
  });

  it("joins identical nonempty bodies with a blank line when a move merges them", async () => {
    const lower = await fixtureBridge.save_draft({ id: "", conversationId: "", text: "same", recipientIds: ["+12025550934"], attachmentIds: [], expectedRevision: "0" });
    const source = await fixtureBridge.save_draft({ id: "", conversationId: "", text: "same", recipientIds: ["+12025550935"], attachmentIds: [], expectedRevision: "0" });
    const merged = await fixtureBridge.save_draft({ id: source.id, conversationId: source.conversationId, text: "same", recipientIds: ["+12025550934"], attachmentIds: [], expectedRevision: source.revision });

    expect(merged).toMatchObject({ id: lower.id, text: "same\n\nsame" });
  });

  it("keeps an intent draft in place for an unchanged, reordered or duplicated recipient set, and refuses to clear its last recipient beside a recipientless draft", async () => {
    const candidate = await fixtureBridge.save_draft({ id: "", conversationId: "", text: "candidate", recipientIds: ["+12025550951", "+12025550952"], attachmentIds: [], expectedRevision: "0" });
    const opened = await fixtureBridge.begin_compose_intent({ conversationId: "conv-aurora", recipientIds: ["+12025550951", "+12025550952"] });
    const reordered = await fixtureBridge.save_draft({ id: opened.id, conversationId: "conv-aurora", text: "a", recipientIds: ["+1 (202) 555-0952", "+12025550951"], attachmentIds: [], expectedRevision: opened.revision });
    expect(reordered).toMatchObject({ id: opened.id, conversationId: "conv-aurora" });
    const duplicated = await fixtureBridge.save_draft({ id: reordered.id, conversationId: "conv-aurora", text: "b", recipientIds: ["+12025550951", "+12025550952", "+12025550951"], attachmentIds: [], expectedRevision: reordered.revision });
    expect(duplicated).toMatchObject({ id: opened.id, conversationId: "conv-aurora" });
    const cleared = await fixtureBridge.save_draft({ id: duplicated.id, conversationId: "conv-aurora", text: "", recipientIds: [], attachmentIds: [], expectedRevision: duplicated.revision });
    expect(cleared).toMatchObject({ id: opened.id, conversationId: "conv-aurora", recipientIds: [] });
    expect((await fixtureBridge.load_state(candidate.conversationId)).draft).toMatchObject({ id: candidate.id });

    const spare = await fixtureBridge.save_draft({ id: "", conversationId: "", text: "", recipientIds: [], attachmentIds: [], expectedRevision: "0" });
    expect(spare.conversationId).not.toBe("conv-aurora");
    const reopened = await fixtureBridge.begin_compose_intent({ conversationId: "conv-aurora", recipientIds: ["+12025550952"] });
    await expect(fixtureBridge.save_draft({ id: reopened.id, conversationId: "conv-aurora", text: "", recipientIds: [], attachmentIds: [], expectedRevision: reopened.revision })).rejects.toMatchObject({ code: "recipientless-draft-exists" });
  });

  it("rejects save and discard of a moved draft id with destination details", async () => {
    const source = await fixtureBridge.save_draft({ id: "", conversationId: "", expectedRevision: "0", text: "source", recipientIds: ["+15555550991"], attachmentIds: [] });
    const target = await fixtureBridge.save_draft({ id: "", conversationId: "", expectedRevision: "0", text: "target", recipientIds: ["+15555550992"], attachmentIds: [] });
    const moved = await fixtureBridge.save_draft({ ...source, expectedRevision: source.revision, recipientIds: target.recipientIds });
    expect(moved.id).toBe(target.id);
    expect(moved.conversationId).not.toBe(source.conversationId);
    const expected = { code: "draft-moved", details: { draftId: moved.id, conversationId: moved.conversationId, currentRevision: moved.revision } };
    const saveResult = await Promise.allSettled([fixtureBridge.save_draft({ ...source, expectedRevision: source.revision })]);
    const discardResult = await Promise.allSettled([fixtureBridge.discard_draft({ id: source.id, conversationId: source.conversationId, expectedRevision: source.revision })]);
    expect.soft(saveResult[0]).toMatchObject({ status: "rejected", reason: expected });
    expect.soft(discardResult[0]).toMatchObject({ status: "rejected", reason: expected });

    const updated = await fixtureBridge.save_draft({ ...moved, expectedRevision: moved.revision, text: "updated" });
    await expect(fixtureBridge.save_draft({ ...source, expectedRevision: source.revision })).rejects.toMatchObject({
      code: "draft-moved",
      details: { draftId: updated.id, conversationId: updated.conversationId, currentRevision: updated.revision },
    });
    const finalTarget = await fixtureBridge.save_draft({ id: "", conversationId: "", expectedRevision: "0", text: "final", recipientIds: ["+15555550993"], attachmentIds: [] });
    const movedAgain = await fixtureBridge.save_draft({ ...updated, expectedRevision: updated.revision, recipientIds: finalTarget.recipientIds });
    await expect(fixtureBridge.discard_draft({ id: source.id, conversationId: source.conversationId, expectedRevision: source.revision })).rejects.toMatchObject({
      code: "draft-moved",
      details: { draftId: movedAgain.id, conversationId: movedAgain.conversationId, currentRevision: movedAgain.revision },
    });
  });

  it("moves a compose draft off adopted history on a recipient change instead of changing that history", async () => {
    const blank = await fixtureBridge.save_draft({ id: "", conversationId: "", text: "", recipientIds: [], attachmentIds: [], expectedRevision: "0" });
    const adopted = await fixtureBridge.save_draft({ id: blank.id, conversationId: blank.conversationId, text: "Reply", recipientIds: ["+12025550123"], attachmentIds: [], expectedRevision: blank.revision });
    const moved = await fixtureBridge.save_draft({ id: adopted.id, conversationId: adopted.conversationId, text: "Group reply", recipientIds: ["+12025550123", "+12025550125"], attachmentIds: [], expectedRevision: adopted.revision });
    const state = await fixtureBridge.load_state(moved.conversationId);

    expect(moved.conversationId).not.toBe("conv-aurora");
    expect(state.draft).toMatchObject({ recipientIds: ["+12025550123", "+12025550125"], text: "Group reply" });
    expect((await fixtureBridge.load_state("conv-aurora")).conversations.find((conversation) => conversation.id === "conv-aurora")?.participants).toEqual(["+12025550123"]);
  });

  it("rejects stale and mismatched saves, and makes empty draft discard idempotent", async () => {
    const blank = await fixtureBridge.save_draft({ id: "", conversationId: "", text: "", recipientIds: [], attachmentIds: [], expectedRevision: "0" });
    await expect(fixtureBridge.save_draft({ id: blank.id, conversationId: blank.conversationId, text: "Late", recipientIds: [], attachmentIds: [], expectedRevision: "0" })).rejects.toMatchObject({ code: "stale-draft" });
    await expect(fixtureBridge.save_draft({ id: blank.id, conversationId: "wrong-conversation", text: "", recipientIds: [], attachmentIds: [], expectedRevision: blank.revision })).rejects.toMatchObject({ code: "invalid-draft" });

    await fixtureBridge.discard_draft({ id: blank.id, conversationId: blank.conversationId, expectedRevision: blank.revision });
    await expect(fixtureBridge.discard_draft({ id: blank.id, conversationId: blank.conversationId, expectedRevision: blank.revision })).resolves.toBeUndefined();

    const nextBlank = await fixtureBridge.save_draft({ id: "", conversationId: "", text: "", recipientIds: [], attachmentIds: [], expectedRevision: "0" });
    const addressed = await fixtureBridge.save_draft({ id: nextBlank.id, conversationId: nextBlank.conversationId, text: "Keep", recipientIds: ["+12025550199"], attachmentIds: [], expectedRevision: nextBlank.revision });
    await expect(fixtureBridge.discard_draft({ id: addressed.id, conversationId: addressed.conversationId, expectedRevision: addressed.revision })).rejects.toMatchObject({ code: "draft-not-discardable" });
  });

  it("opens and closes a compose intent without changing conversation history", async () => {
    const opened = await fixtureBridge.begin_compose_intent({ conversationId: "conv-aurora", recipientIds: ["+12025550123"] });
    const row = (await fixtureBridge.load_state("conv-aurora")).conversations.find(item => item.id === "conv-aurora");
    expect(row).toMatchObject({ composeIntent: true, draftOnly: false });
    const closed = await fixtureBridge.end_compose_intent({ id: opened.id, conversationId: opened.conversationId, expectedRevision: opened.revision });
    expect(closed).toEqual(opened);
    expect((await fixtureBridge.load_state("conv-aurora")).conversations.find(item => item.id === "conv-aurora")).toMatchObject({ composeIntent: false, draftOnly: false });
  });

  it("refuses a compose intent the host refuses: no history, an empty, oversized or malformed list", async () => {
    const oversized = Array.from({ length: 21 }, (_, index) => `+1202555${String(1000 + index)}`);
    await expect(fixtureBridge.begin_compose_intent({ conversationId: "conv-aurora", recipientIds: [] })).rejects.toMatchObject({ code: "invalid-request" });
    await expect(fixtureBridge.begin_compose_intent({ conversationId: "conv-aurora", recipientIds: oversized })).rejects.toMatchObject({ code: "invalid-request" });
    await expect(fixtureBridge.begin_compose_intent({ conversationId: "conv-aurora", recipientIds: ["not a number"] })).rejects.toMatchObject({ code: "invalid-request" });
    await expect(fixtureBridge.begin_compose_intent({ conversationId: "conv-short-code", recipientIds: ["+12025550123"] })).rejects.toMatchObject({ code: "invalid-request" });
    await expect(fixtureBridge.begin_compose_intent({ conversationId: "conv-unknown", recipientIds: ["+12025550123"] })).rejects.toMatchObject({ code: "invalid-request" });
  });

  it("canonicalises and de-duplicates the recipients of a compose intent", async () => {
    const opened = await fixtureBridge.begin_compose_intent({ conversationId: "conv-aurora", recipientIds: ["+1 (202) 555-0123", "+12025550123"] });
    expect(opened.recipientIds).toEqual(["+12025550123"]);
  });

  it("requires history to end a flag-only intent and refuses a stale revision", async () => {
    const source = await fixtureBridge.save_draft({ id: "", conversationId: "", expectedRevision: "0", text: "new", recipientIds: ["+15555550911"], attachmentIds: [] });
    expect(source.conversationId).not.toBe("conv-aurora");
    await expect(fixtureBridge.end_compose_intent({ id: source.id, conversationId: source.conversationId, expectedRevision: source.revision })).rejects.toMatchObject({ code: "invalid-request" });

    const opened = await fixtureBridge.begin_compose_intent({ conversationId: "conv-aurora", recipientIds: ["+12025550123"] });
    await expect(fixtureBridge.end_compose_intent({ id: opened.id, conversationId: "conv-aurora", expectedRevision: "99" })).rejects.toMatchObject({ code: "stale-draft" });
    await fixtureBridge.end_compose_intent({ id: opened.id, conversationId: "conv-aurora", expectedRevision: opened.revision });
  });

  it("moves the intent with a draft that changes recipients, so the origin row stops reporting it", async () => {
    const opened = await fixtureBridge.begin_compose_intent({ conversationId: "conv-aurora", recipientIds: ["+12025550123"] });
    const moved = await fixtureBridge.save_draft({ id: opened.id, conversationId: "conv-aurora", text: "", recipientIds: ["+12025550199"], attachmentIds: [], expectedRevision: opened.revision });
    const state = await fixtureBridge.load_state("conv-aurora");
    expect(state.conversations.find(item => item.id === "conv-aurora")).toMatchObject({ composeIntent: false, draftOnly: false });
    expect(state.conversations.find(item => item.id === moved.conversationId)).toMatchObject({ composeIntent: true, draftOnly: true });
  });

  it("returns a history-less draft to its origin, clears the origin's intent, and redirects the old draft ID", async () => {
    const source = await fixtureBridge.save_draft({ id: "", conversationId: "", expectedRevision: "0", text: "draft", recipientIds: ["+15555550997"], attachmentIds: ["file"] });
    const state = await fixtureBridge.load_state(source.conversationId);
    expect(state.conversations.find(item => item.id === source.conversationId)).toMatchObject({ composeIntent: true, draftOnly: true });
    const returned = await fixtureBridge.end_compose_intent({ id: source.id, conversationId: source.conversationId, expectedRevision: source.revision, returnToConversationId: "conv-aurora" });
    expect(returned).toMatchObject({ conversationId: "conv-aurora", recipientIds: [], attachmentIds: ["file"] });
    expect(returned.id).not.toBe(source.id);
    expect(returned.revision).toBe(String(Number(source.revision) + 1));
    expect(returned.text).toContain("draft");
    const after = await fixtureBridge.load_state("conv-aurora");
    expect(after.conversations.some(item => item.id === source.conversationId)).toBe(false);
    expect(after.conversations.find(item => item.id === "conv-aurora")).toMatchObject({ composeIntent: false, draftOnly: false });
    await expect(fixtureBridge.save_draft({ id: source.id, conversationId: source.conversationId, text: "late", recipientIds: ["+15555550997"], attachmentIds: [], expectedRevision: source.revision }))
      .rejects.toMatchObject({ code: "draft-moved", details: { conversationId: "conv-aurora", draftId: returned.id } });
  });

  it("returns into an origin's stored draft at its revision plus one, merging the text", async () => {
    const origin = await fixtureBridge.save_draft({ id: "", conversationId: "conv-aurora", text: "origin", recipientIds: [], attachmentIds: [], expectedRevision: "0" });
    const source = await fixtureBridge.save_draft({ id: "", conversationId: "", text: "draft", recipientIds: ["+12025550981"], attachmentIds: [], expectedRevision: "0" });
    const returned = await fixtureBridge.end_compose_intent({ id: source.id, conversationId: source.conversationId, expectedRevision: source.revision, returnToConversationId: "conv-aurora" });

    expect(returned).toMatchObject({ id: origin.id, conversationId: "conv-aurora", text: "origin\n\ndraft", revision: String(Number(origin.revision) + 1), recipientIds: [] });
  });

  it("answers an end with a known draft id under the wrong conversation as invalid-draft", async () => {
    const source = await fixtureBridge.save_draft({ id: "", conversationId: "", text: "draft", recipientIds: ["+12025550971"], attachmentIds: [], expectedRevision: "0" });
    await expect(fixtureBridge.end_compose_intent({ id: source.id, conversationId: "conv-aurora", expectedRevision: source.revision })).rejects.toMatchObject({ code: "invalid-draft" });
  });

  it("refuses a return from a conversation with history and a return to one without", async () => {
    const opened = await fixtureBridge.begin_compose_intent({ conversationId: "conv-aurora", recipientIds: ["+12025550123"] });
    await expect(fixtureBridge.end_compose_intent({ id: opened.id, conversationId: "conv-aurora", expectedRevision: opened.revision, returnToConversationId: "conv-river" })).rejects.toMatchObject({ code: "invalid-request" });
    await fixtureBridge.end_compose_intent({ id: opened.id, conversationId: "conv-aurora", expectedRevision: opened.revision });
  });
});

describe("diagnostics fixture and missing host", () => {
  afterEach(() => {
    resetFixtureDiagnosticsForTests();
  });

  it("seeds retained logs, grows them only while recording, and cancels an export with nothing retained", async () => {
    expect(await fixtureBridge.get_diagnostics_state!()).toMatchObject({ enabled: false, retainedBytes: 1.5 * 1024 * 1024, limitBytes: 4 * 1024 * 1024 });

    await fixtureBridge.set_diagnostics_enabled!({ enabled: true });
    const recordingBytes = (await fixtureBridge.get_diagnostics_state!()).retainedBytes;
    expect(recordingBytes).toBeGreaterThan(1.5 * 1024 * 1024);

    await fixtureBridge.set_diagnostics_enabled!({ enabled: false });
    const stoppedBytes = (await fixtureBridge.get_diagnostics_state!()).retainedBytes;
    expect(await fixtureBridge.get_diagnostics_state!()).toMatchObject({ enabled: false, retainedBytes: stoppedBytes });
    expect(stoppedBytes).toBe(recordingBytes);

    expect(await fixtureBridge.export_diagnostics_log!()).toEqual({ outcome: "saved" });
    await fixtureBridge.clear_diagnostics_log!();
    expect(await fixtureBridge.export_diagnostics_log!()).toEqual({ outcome: "cancelled" });
  });

  it("omits the diagnostics methods from the missing-host bridge", () => {
    expect(hasDiagnosticsBridge(missingHostBridge)).toBe(false);
    expect(missingHostBridge.get_diagnostics_state).toBeUndefined();
    expect(missingHostBridge.clear_diagnostics_log).toBeUndefined();
  });
});

describe("plugin native bridge commands", () => {
  beforeEach(() => invokeMock.mockReset());

  it("invokes each plugin command with its exact argument object", async () => {
    const surface = { kind: "view", id: "notes" } as const;
    const renderRequest: PluginSurfaceRequest = { pluginId: "com.example.notes", surface, locale: "en-US", theme: "light" };
    const actionRequest: PluginActionRequest = {
      pluginId: "com.example.notes",
      surface,
      event: { type: "click", id: "save" },
      locale: "en-US",
      theme: "light",
    };
    invokeMock.mockResolvedValue(undefined);

    await tauriBridge.plugins_list!();
    await tauriBridge.plugin_pick_package!("folder");
    await tauriBridge.plugin_install!("preview-1");
    await tauriBridge.plugin_set_enabled!("com.example.notes", false);
    await tauriBridge.plugin_reload!("com.example.notes");
    await tauriBridge.plugin_remove!("com.example.notes");
    await tauriBridge.plugin_render!(renderRequest);
    await tauriBridge.plugin_action!(actionRequest);
    await tauriBridge.plugin_resolve_link!("https://github.com/mattv8/peppy-plugins#whatsapp", "request-1");
    await tauriBridge.plugin_fetch_update!("pro.peppy.whatsapp", "request-2");
    await tauriBridge.plugin_cancel_download!("request-1");
    await tauriBridge.plugin_check_updates!("pro.peppy.whatsapp");
    await tauriBridge.plugin_set_update_checks!("pro.peppy.whatsapp", false);

    expect(invokeMock).toHaveBeenNthCalledWith(1, "plugins_list", undefined);
    expect(invokeMock).toHaveBeenNthCalledWith(2, "plugin_pick_package", { source: "folder" });
    expect(invokeMock).toHaveBeenNthCalledWith(3, "plugin_install", { previewId: "preview-1" });
    expect(invokeMock).toHaveBeenNthCalledWith(4, "plugin_set_enabled", { id: "com.example.notes", enabled: false });
    expect(invokeMock).toHaveBeenNthCalledWith(5, "plugin_reload", { id: "com.example.notes" });
    expect(invokeMock).toHaveBeenNthCalledWith(6, "plugin_remove", { id: "com.example.notes" });
    expect(invokeMock).toHaveBeenNthCalledWith(7, "plugin_render", { request: renderRequest });
    expect(invokeMock).toHaveBeenNthCalledWith(8, "plugin_action", { request: actionRequest });
    expect(invokeMock).toHaveBeenNthCalledWith(9, "plugin_resolve_link", { url: "https://github.com/mattv8/peppy-plugins#whatsapp", requestId: "request-1" });
    expect(invokeMock).toHaveBeenNthCalledWith(10, "plugin_fetch_update", { id: "pro.peppy.whatsapp", requestId: "request-2" });
    expect(invokeMock).toHaveBeenNthCalledWith(11, "plugin_cancel_download", { requestId: "request-1" });
    expect(invokeMock).toHaveBeenNthCalledWith(12, "plugin_check_updates", { id: "pro.peppy.whatsapp" });
    expect(invokeMock).toHaveBeenNthCalledWith(13, "plugin_set_update_checks", { id: "pro.peppy.whatsapp", enabled: false });
    expect(invokeMock).toHaveBeenCalledTimes(13);
  });

  it("forwards the plugins-changed event to its listener, and stops listening when unsubscribed", async () => {
    const listener = vi.fn();
    eventMock.windowListen.mockReset();
    eventMock.windowListen.mockImplementation(async (event: string, handler: (event: { payload: unknown }) => void) => {
      eventMock.windowHandlers.set(event, handler);
      return eventMock.windowStop;
    });
    eventMock.windowStop.mockClear();
    const unsubscribe = tauriBridge.subscribe_plugins_changed!(listener);
    await (unsubscribe as { ready?: Promise<void> }).ready;
    eventMock.windowHandlers.get("peppy://plugins-changed")?.({ payload: null });
    expect(eventMock.windowListen).toHaveBeenCalledWith("peppy://plugins-changed", expect.any(Function));
    expect(listener).toHaveBeenCalledTimes(1);
    unsubscribe();
    expect(eventMock.windowStop).toHaveBeenCalled();
  });
});

describe("fixture candidate order, ids, markers and group names", () => {
  let fixture: typeof import("./fixtureBridge");

  beforeEach(async () => {
    vi.resetModules();
    fixture = await import("./fixtureBridge");
  });

  it("lands a recipient change on the newest conversation with history that matches, not the first listed one", async () => {
    fixture.setFixtureParticipantsForTests("conv-aurora", ["+12025550971"]);
    fixture.setFixtureParticipantsForTests("conv-river", ["+12025550971"]);
    fixture.addFixtureMessageForTests("conv-river", { id: "message-river-newer", revision: "1", sender: "other", body: "Newer", timestamp: "9999999999999", attachments: [] });
    const source = await fixture.fixtureBridge.save_draft({ id: "", conversationId: "", text: "draft", recipientIds: ["+12025550972"], attachmentIds: [], expectedRevision: "0" });
    const moved = await fixture.fixtureBridge.save_draft({ id: source.id, conversationId: source.conversationId, text: "draft", recipientIds: ["+12025550971"], attachmentIds: [], expectedRevision: source.revision });
    expect(moved.conversationId).toBe("conv-river");
  });

  it("lands on a newer stored draft before an older one with the same recipients", async () => {
    const older = await fixture.fixtureBridge.save_draft({ id: "", conversationId: "", text: "older", recipientIds: ["+12025550981"], attachmentIds: [], expectedRevision: "0" });
    await fixture.fixtureBridge.begin_compose_intent({ conversationId: "conv-aurora", recipientIds: ["+12025550981"] });
    const source = await fixture.fixtureBridge.save_draft({ id: "", conversationId: "", text: "draft", recipientIds: ["+12025550982"], attachmentIds: [], expectedRevision: "0" });
    const moved = await fixture.fixtureBridge.save_draft({ id: source.id, conversationId: source.conversationId, text: "draft", recipientIds: ["+12025550981"], attachmentIds: [], expectedRevision: source.revision });
    expect(moved.conversationId).toBe("conv-aurora");
    expect((await fixture.fixtureBridge.load_state(older.conversationId)).draft).toMatchObject({ id: older.id, text: "older" });
  });

  it("does not let a history-less listed row win a match by its participants alone", async () => {
    const created = await fixture.fixtureBridge.save_draft({ id: "", conversationId: "", text: "new", recipientIds: ["+18015551234", "+15555550199"], attachmentIds: [], expectedRevision: "0" });
    expect(created.conversationId).not.toBe("conv-group-numbers");
  });

  it("reports the compose marker on an initial compose that lands on established history", async () => {
    fixture.setFixtureParticipantsForTests("conv-aurora", ["+12025550995"]);
    const created = await fixture.fixtureBridge.save_draft({ id: "", conversationId: "", text: "new", recipientIds: ["+12025550995"], attachmentIds: [], expectedRevision: "0" });
    expect(created.conversationId).toBe("conv-aurora");
    expect((await fixture.fixtureBridge.load_state("conv-aurora")).conversations.find((item) => item.id === "conv-aurora")).toMatchObject({ composeIntent: true, draftOnly: false });
  });

  it("gives an origin returned after a fork a fresh id, answers its displaced id as moved, and refuses a displaced id paired with another conversation", async () => {
    const origin = await fixture.fixtureBridge.begin_compose_intent({ conversationId: "conv-aurora", recipientIds: ["+12025550961"] });
    const fork = await fixture.fixtureBridge.save_draft({ id: origin.id, conversationId: "conv-aurora", text: "reply", recipientIds: ["+12025550962"], attachmentIds: [], expectedRevision: origin.revision });
    expect(fork.conversationId).not.toBe("conv-aurora");
    await expect(fixture.fixtureBridge.save_draft({ id: origin.id, conversationId: fork.conversationId, text: "late", recipientIds: [], attachmentIds: [], expectedRevision: origin.revision })).rejects.toMatchObject({ code: "invalid-draft" });
    await expect(fixture.fixtureBridge.end_compose_intent({ id: origin.id, conversationId: fork.conversationId, expectedRevision: origin.revision })).rejects.toMatchObject({ code: "invalid-draft" });
    await expect(fixture.fixtureBridge.save_draft({ id: origin.id, conversationId: "conv-aurora", text: "late", recipientIds: [], attachmentIds: [], expectedRevision: origin.revision })).rejects.toMatchObject({ code: "draft-moved", details: { draftId: fork.id } });

    const returned = await fixture.fixtureBridge.end_compose_intent({ id: fork.id, conversationId: fork.conversationId, expectedRevision: fork.revision, returnToConversationId: "conv-aurora" });
    expect(returned.id).not.toBe(origin.id);
    await expect(fixture.fixtureBridge.save_draft({ id: origin.id, conversationId: "conv-aurora", text: "late", recipientIds: [], attachmentIds: [], expectedRevision: origin.revision })).rejects.toMatchObject({ code: "draft-moved", details: { draftId: returned.id } });
    await expect(fixture.fixtureBridge.save_draft({ id: fork.id, conversationId: "conv-aurora", text: "late", recipientIds: [], attachmentIds: [], expectedRevision: fork.revision })).rejects.toMatchObject({ code: "invalid-draft" });
  });

  it("keeps a valid group name through a fork and a merge while two recipients remain", async () => {
    const origin = await fixture.fixtureBridge.begin_compose_intent({ conversationId: "conv-aurora", recipientIds: ["+12025550971"] });
    const fork = await fixture.fixtureBridge.save_draft({ id: origin.id, conversationId: "conv-aurora", text: "reply", recipientIds: ["+12025550972", "+12025550973"], groupName: "Team", attachmentIds: [], expectedRevision: origin.revision });
    expect(fork).toMatchObject({ groupName: "Team" });
    const lower = await fixture.fixtureBridge.save_draft({ id: "", conversationId: "", text: "lower", recipientIds: ["+12025550974", "+12025550973"], attachmentIds: [], expectedRevision: "0" });
    const merged = await fixture.fixtureBridge.save_draft({ id: fork.id, conversationId: fork.conversationId, text: "reply", recipientIds: ["+12025550974", "+12025550973"], groupName: "Team two", attachmentIds: [], expectedRevision: fork.revision });
    expect(merged).toMatchObject({ id: lower.id, groupName: "Team two" });
  });

  it("clears the group name on a return, and keeps none for a single recipient", async () => {
    const source = await fixture.fixtureBridge.save_draft({ id: "", conversationId: "", text: "draft", recipientIds: ["+12025550973", "+12025550974"], groupName: "Team", attachmentIds: [], expectedRevision: "0" });
    expect(source).toMatchObject({ groupName: "Team" });
    const single = await fixture.fixtureBridge.save_draft({ id: source.id, conversationId: source.conversationId, text: "draft", recipientIds: ["+12025550973"], groupName: "Team", attachmentIds: [], expectedRevision: source.revision });
    expect(single.groupName).toBeUndefined();
    const returned = await fixture.fixtureBridge.end_compose_intent({ id: single.id, conversationId: single.conversationId, expectedRevision: single.revision, returnToConversationId: "conv-aurora" });
    expect(returned).toMatchObject({ conversationId: "conv-aurora" });
    expect(returned.groupName).toBeUndefined();
  });
});

describe("fixture round 3", () => {
  it("breaks an equal history timestamp in favour of the later-listed conversation", async () => {
    vi.resetModules();
    const fixture = await import("./fixtureBridge");
    fixture.setFixtureParticipantsForTests("conv-aurora", ["+12025550997"]);
    fixture.setFixtureParticipantsForTests("conv-river", ["+12025550997"]);
    fixture.addFixtureMessageForTests("conv-aurora", { id: "message-aurora-tie", revision: "1", sender: "other", body: "Tie", timestamp: "9999999999999", attachments: [] });
    fixture.addFixtureMessageForTests("conv-river", { id: "message-river-tie", revision: "1", sender: "other", body: "Tie", timestamp: "9999999999999", attachments: [] });
    const source = await fixture.fixtureBridge.save_draft({ id: "", conversationId: "", text: "draft", recipientIds: ["+12025550998"], attachmentIds: [], expectedRevision: "0" });
    const moved = await fixture.fixtureBridge.save_draft({ id: source.id, conversationId: source.conversationId, text: "draft", recipientIds: ["+12025550997"], attachmentIds: [], expectedRevision: source.revision });
    expect(moved.conversationId).toBe("conv-river");
  });
});
