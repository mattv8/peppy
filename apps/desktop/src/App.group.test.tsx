import "@testing-library/jest-dom/vitest";
import { resetAppStorage } from "./test-support/appSetup";
import { conversationWireDefaults } from "./test-support/conversationWireDefaults";
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { ConversationView, GroupView, MessageView, SendResultView, TypingSignal } from "@peppy/desktop-ui/bridge-contracts";
import { App } from "./App";
import { bridge, fixtureBridge, type DesktopSnapshot } from "./bridge/bridge";
import { peppyCopy } from "./generated/peppyCopy";

const GROUP_ID = "conv-group-test";
const NEW_ID = "conv-new-group";
const MEMBERS = ["+15555550142", "+15555550199"];

let base: DesktopSnapshot;
let snapshot: DesktopSnapshot;

beforeEach(async () => {
  window.history.replaceState({}, "", "/");
  vi.restoreAllMocks();
  resetAppStorage();
  base = structuredClone(await fixtureBridge.load_state());
  vi.spyOn(bridge, "load_state").mockImplementation(async (conversationId) => ({
    ...structuredClone(snapshot),
    activeConversationId: conversationId ?? snapshot.activeConversationId,
  }));
  vi.spyOn(bridge, "subscribe").mockReturnValue(() => undefined);
  vi.spyOn(bridge, "subscribe_lifecycle").mockReturnValue(() => undefined);
  vi.spyOn(bridge, "subscribe_lifecycle_finished").mockReturnValue(() => undefined);
  vi.spyOn(bridge, "set_notification_context").mockResolvedValue();
  vi.spyOn(bridge, "mark_seen").mockResolvedValue();
  vi.spyOn(bridge, "save_draft").mockImplementation(async (input) => ({
    id: input.id || "draft-created",
    conversationId: input.conversationId || "conv-created",
    text: input.text,
    recipientIds: input.recipientIds,
    attachmentIds: input.attachmentIds,
    groupName: input.groupName,
    gatewayId: input.gatewayId,
    simId: input.simId,
    revision: String(Number(input.expectedRevision) + 1),
  }));
  snapshot = { ...base };
});

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

const group = (overrides: Partial<GroupView> = {}): GroupView => ({
  notices: [],
  members: MEMBERS,
  state: "live",
  memberRevision: "3",
  canCreate: false,
  createNeedsConfirmation: false, canChangeMembers: false, canChangeName: false, memberChanges: [], memberChangeSettling: false,
  ...overrides,
});

const groupConversation = (overrides: Partial<ConversationView> = {}): ConversationView => ({
  ...conversationWireDefaults,
  id: GROUP_ID,
  name: "Weekend crew",
  preview: "",
  unread: 0,
  participants: MEMBERS,
  messages: [],
  group: group({ name: "Weekend crew" }),
  ...overrides,
});

const message = (overrides: Partial<MessageView> & Pick<MessageView, "id">): MessageView => ({
  revision: "1",
  sender: "other",
  senderAddress: MEMBERS[0],
  body: "hello",
  timestamp: "1000",
  transport: "rcs",
  attachments: [],
  ...overrides,
});

/** A snapshot whose active conversation is `conversations[0]`, with RCS eligibility for it. */
function useSnapshot(conversations: ConversationView[], draft: Partial<NonNullable<DesktopSnapshot["draft"]>> = {}) {
  const gateway = { ...base.gateways[0], simulated: false };
  const expiresAtMs = String(Date.now() + 60_000);
  snapshot = {
    ...base,
    mode: "native",
    gateways: [gateway],
    conversations,
    activeConversationId: conversations[0].id,
    draft: { id: "draft-group", conversationId: conversations[0].id, text: "", recipientIds: [], attachmentIds: [], gatewayId: gateway.id, simId: gateway.simId, revision: "1", ...draft },
    rcsStatus: {
      gateways: [{ gatewayId: gateway.id, state: "linked", current: true, available: true, healthy: true, phoneResponsive: true, observedAtMs: "0", capabilityRevision: "1", expiresAtMs }],
      eligibilities: [{ conversationId: conversations[0].id, gatewayId: gateway.id, eligibility: "eligible", observedAtMs: "0", mappingRevision: "1", expiresAtMs }],
    },
  };
}

/** A two-recipient draft that has no conversation yet, as the new-conversation composer uses. */
const newGroupConversation = (): ConversationView => ({ ...conversationWireDefaults, id: NEW_ID, name: "", preview: "", unread: 0, participants: [], messages: [], draftOnly: true, composeIntent: true });

async function typeText(text: string) {
  const textarea = await screen.findByRole<HTMLTextAreaElement>("textbox", { name: "Message" });
  fireEvent.change(textarea, { target: { value: text } });
  return textarea;
}

const sentAt = (sendDraft: { mock: { calls: unknown[][] } }, call: number) => sendDraft.mock.calls[call]?.[0] as Record<string, unknown>;

/** The main Send button, once the draft can be sent. */
async function sendButton() {
  return waitFor(() => {
    const button = screen.getByRole("button", { name: "Send" });
    expect(button).toBeEnabled();
    return button;
  });
}

describe("group header and details", () => {
  it("opens the details dialog from the header and returns focus to the button", async () => {
    useSnapshot([groupConversation({ messages: [message({ id: "typing-message" })] })]);
    render(<App />);

    const button = await waitFor(() => {
      const found = document.getElementById("header-group-details");
      expect(found).toBeInTheDocument();
      return found!;
    });
    expect(button).toHaveAttribute("aria-haspopup", "dialog");
    fireEvent.click(button);

    expect(document.getElementById("group-details-dialog")).toBeInTheDocument();
    expect(document.getElementById(`group-member-${MEMBERS[0]}`)).toBeInTheDocument();
    fireEvent.click(document.getElementById("group-details-close")!);
    expect(document.getElementById("group-details-dialog")).toBeNull();
  });

  it("opens the details dialog for an RCS-only group with no participants and lists its members", async () => {
    useSnapshot([groupConversation({ participants: [] })]);
    render(<App />);
    const button = await waitFor(() => {
      const found = document.getElementById("header-group-details");
      expect(found).toBeInTheDocument();
      return found!;
    });
    fireEvent.click(button);
    expect(document.getElementById("group-details-dialog")).toBeInTheDocument();
    expect(document.getElementById(`group-member-${MEMBERS[0]}`)).toBeInTheDocument();
    expect(document.getElementById(`group-member-${MEMBERS[1]}`)).toBeInTheDocument();
  });

  it("titles a named group with its name and an unnamed group with its member count", async () => {
    useSnapshot([groupConversation()]);
    const { unmount } = render(<App />);
    await waitFor(() => expect(document.querySelector("[data-header-title]")).toHaveTextContent("Weekend crew"));
    expect(document.querySelector("[data-conversation-participants]")!.textContent).not.toContain("people");
    unmount();

    useSnapshot([groupConversation({ name: "", group: group() })]);
    render(<App />);
    await waitFor(() => expect(document.querySelector("[data-conversation-participants]")).toHaveTextContent(peppyCopy.group_header_count.replace("{count}", "3")));
  });

  it("shows the RCS badge marked paused for a paused group, and the MMS badge for an unlinked group", async () => {
    useSnapshot([groupConversation({ group: group({ state: "paused", name: "Weekend crew" }) })]);
    const { unmount } = render(<App />);
    await waitFor(() => expect(document.getElementById("conversation-rcs-badge")).toHaveAttribute("data-paused", "true"));
    expect(document.getElementById("conversation-rcs-notice")).toHaveAttribute("data-rcs-notice", "group-paused");
    unmount();

    useSnapshot([groupConversation({ group: group({ state: "unlinked", name: "Weekend crew" }) })]);
    render(<App />);
    await waitFor(() => expect(document.getElementById("conversation-mms-badge")).toBeInTheDocument());
    expect(document.getElementById("conversation-rcs-badge")).toBeNull();
  });
});

describe("group name and send", () => {
  it("shows the group name field only for two or more recipients", async () => {
    useSnapshot([newGroupConversation()], { recipientIds: [MEMBERS[0]] });
    const { unmount } = render(<App />);
    await screen.findByRole("textbox", { name: "Message" });
    expect(document.getElementById("new-group-name")).toBeNull();
    unmount();

    useSnapshot([newGroupConversation()], { recipientIds: MEMBERS });
    render(<App />);
    await waitFor(() => expect(document.getElementById("new-group-name")).toBeInTheDocument());
    expect(document.getElementById("new-group-kind")).toHaveAttribute("data-recipient-group");
  });

  it("sends the trimmed group name with the new group's draft", async () => {
    useSnapshot([newGroupConversation()], { recipientIds: MEMBERS });
    const sendDraft = vi.spyOn(bridge, "send_draft").mockResolvedValue({ accepted: true, status: "submitted", revision: "2" });
    render(<App />);
    const name = await waitFor(() => {
      const field = document.getElementById("new-group-name") as HTMLInputElement | null;
      expect(field).toBeInTheDocument();
      return field!;
    });
    fireEvent.change(name, { target: { value: "  Sunday   crew " } });
    await typeText("See you");
    fireEvent.click(await sendButton());

    await waitFor(() => expect(sendDraft).toHaveBeenCalledTimes(1));
    expect(sentAt(sendDraft, 0)).toMatchObject({ groupName: "Sunday crew", recipientIds: MEMBERS });
    expect(sentAt(sendDraft, 0)).not.toHaveProperty("expectedMemberRevision");
  });

  it("sends the composer's member revision on every group send", async () => {
    useSnapshot([groupConversation()]);
    const sendDraft = vi.spyOn(bridge, "send_draft").mockResolvedValue({ accepted: true, status: "submitted", revision: "2" });
    render(<App />);
    await typeText("Hi all");
    fireEvent.click(await sendButton());

    await waitFor(() => expect(sendDraft).toHaveBeenCalledTimes(1));
    expect(sentAt(sendDraft, 0)).toMatchObject({ expectedMemberRevision: "3" });
  });

  it("sends the member revision for a group without participants or explicit recipients", async () => {
    useSnapshot([groupConversation({ participants: undefined, messages: [message({ id: "link-message" })] })], { recipientIds: [] });
    const sendDraft = vi.spyOn(bridge, "send_draft").mockResolvedValue({ accepted: true, status: "submitted", revision: "2" });
    render(<App />);
    await typeText("Hi all");
    fireEvent.click(await sendButton());

    await waitFor(() => expect(sendDraft).toHaveBeenCalledTimes(1));
    expect(sentAt(sendDraft, 0)).toMatchObject({ recipientIds: [], expectedMemberRevision: "3" });
  });

  it("keeps the click-time member revision while the draft flush is pending", async () => {
    useSnapshot([groupConversation()]);
    let notify = () => {};
    vi.mocked(bridge.subscribe).mockImplementation((listener) => { notify = listener; return () => {}; });
    let release = () => {};
    const save = vi.mocked(bridge.save_draft).getMockImplementation()!;
    vi.mocked(bridge.save_draft).mockImplementation(async (input) => {
      await new Promise<void>((resolve) => { release = resolve; });
      return save(input);
    });
    const sendDraft = vi.spyOn(bridge, "send_draft").mockResolvedValue({ accepted: true, status: "submitted", revision: "2" });
    render(<App />);
    await typeText("Hi all");
    fireEvent.click(await sendButton());
    await waitFor(() => expect(bridge.save_draft).toHaveBeenCalled());
    snapshot = { ...snapshot, conversations: [groupConversation({ group: group({ memberRevision: "4", name: "Updated crew" }) })] };
    await act(async () => { notify(); });
    await waitFor(() => expect(document.querySelector("[data-header-title]")).toHaveTextContent("Updated crew"));
    await act(async () => { release(); });
    await waitFor(() => expect(sendDraft).toHaveBeenCalledTimes(1));
    expect(sentAt(sendDraft, 0)).toMatchObject({ expectedMemberRevision: "3" });
  });

  it("uses the resolved group's revision when a new compose is sent", async () => {
    const members = ["+12025550100", "+12025550101"];
    useSnapshot([groupConversation({ participants: members, group: group({ members, name: "Weekend crew" }) })]);
    let release = () => {};
    const save = vi.mocked(bridge.save_draft).getMockImplementation()!;
    vi.mocked(bridge.save_draft).mockImplementationOnce(async (input) => {
      await new Promise<void>((resolve) => { release = resolve; });
      return { ...await save(input), conversationId: GROUP_ID };
    });
    const sendDraft = vi.spyOn(bridge, "send_draft").mockResolvedValue({ accepted: true, status: "submitted", revision: "2" });
    render(<App />);
    await screen.findAllByText("Weekend crew");
    fireEvent.click(screen.getByRole("button", { name: "New conversation" }));
    const recipients = await screen.findByLabelText("Recipients");
    for (const member of members) {
      fireEvent.change(recipients, { target: { value: member } });
      fireEvent.keyDown(recipients, { key: "Enter" });
      await waitFor(() => expect(recipients).toHaveValue(""));
    }
    await typeText("Hi all");
    fireEvent.click(await sendButton());
    await waitFor(() => expect(bridge.save_draft).toHaveBeenCalled());
    await act(async () => { release(); });
    await waitFor(() => expect(sendDraft).toHaveBeenCalledTimes(1));
    expect(sentAt(sendDraft, 0)).toMatchObject({ conversationId: GROUP_ID, expectedMemberRevision: "3" });
  });

  it("sends the group's member revision for an RCS-only group reply with no participants", async () => {
    useSnapshot([groupConversation({ participants: [] })]);
    const sendDraft = vi.spyOn(bridge, "send_draft").mockResolvedValue({ accepted: true, status: "submitted", revision: "2" });
    render(<App />);
    await typeText("Hi all");
    fireEvent.click(await sendButton());

    await waitFor(() => expect(sendDraft).toHaveBeenCalledTimes(1));
    expect(sentAt(sendDraft, 0)).toMatchObject({ expectedMemberRevision: "3" });
  });

  it("sends the new member revision once the group's roster has changed", async () => {
    useSnapshot([groupConversation({ participants: [] })]);
    const sendDraft = vi.spyOn(bridge, "send_draft").mockResolvedValue({ accepted: true, status: "submitted", revision: "2" });
    const first = render(<App />);
    await typeText("First");
    fireEvent.click(await sendButton());
    await waitFor(() => expect(sendDraft).toHaveBeenCalledTimes(1));
    first.unmount();

    useSnapshot([groupConversation({ participants: [], group: group({ name: "Weekend crew", memberRevision: "5" }) })]);
    render(<App />);
    await typeText("Second");
    fireEvent.click(await sendButton());
    await waitFor(() => expect(sendDraft).toHaveBeenCalledTimes(2));
    expect(sentAt(sendDraft, 1)).toMatchObject({ expectedMemberRevision: "5" });
  });

  it("sends no member revision for a one-to-one reply", async () => {
    useSnapshot([groupConversation({ group: undefined, participants: ["+15555550142"] })]);
    const sendDraft = vi.spyOn(bridge, "send_draft").mockResolvedValue({ accepted: true, status: "submitted", revision: "2" });
    render(<App />);
    await typeText("Just you");
    fireEvent.click(await sendButton());

    await waitFor(() => expect(sendDraft).toHaveBeenCalledTimes(1));
    expect(sentAt(sendDraft, 0)).not.toHaveProperty("expectedMemberRevision");
  });
});

describe("group details button gate (as at HEAD, plus the RCS-only group)", () => {
  it("renders the details button for a withdrawn group and opens its left view, with no add-people button", async () => {
    useSnapshot([groupConversation({ group: group({ name: "Weekend crew", state: "withdrawn" }) })]);
    render(<App />);
    const button = await waitFor(() => {
      const found = document.getElementById("header-group-details");
      expect(found).toBeInTheDocument();
      return found!;
    });
    fireEvent.click(button);
    const dialog = document.getElementById("group-details-dialog");
    expect(dialog).toBeInTheDocument();
    expect(dialog).toHaveTextContent(peppyCopy.group_details_connection_left);
    expect(document.getElementById("header-add-people")).toBeNull();
  });

  it("renders the details button for a draft-only group row, as at HEAD", async () => {
    useSnapshot([groupConversation({ draftOnly: true })]);
    render(<App />);
    await waitFor(() => expect(document.getElementById("header-group-details")).toBeInTheDocument());
  });

  it("renders the details button for a network group row, as at HEAD", async () => {
    useSnapshot([groupConversation({ source: { network: "whatsapp" } as unknown as ConversationView["source"] })]);
    render(<App />);
    await waitFor(() => expect(document.getElementById("header-group-details")).toBeInTheDocument());
  });
});

describe("send refusals", () => {
  it("disables group-send-updated while a retry send is in flight and ignores duplicate clicks", async () => {
    useSnapshot([groupConversation()]);
    const members = [...MEMBERS, "+15555550123"];
    const refusal: SendResultView = { accepted: false, status: "failed-before-submit", reason: "members_changed", group: { members, memberRevision: "4" } };
    let releaseSave = () => {};
    const save = vi.mocked(bridge.save_draft).getMockImplementation()!;
    let releaseSend = () => {};
    const sendDraft = vi.spyOn(bridge, "send_draft").mockResolvedValueOnce(refusal).mockImplementationOnce(
      () => new Promise<SendResultView>((resolve) => { releaseSend = () => resolve({ accepted: true, status: "submitted", revision: "3" }); }),
    );
    render(<App />);
    await typeText("Keep me");
    fireEvent.click(await sendButton());
    const alert = await waitFor(() => {
      const found = document.getElementById("composer-group-changed");
      expect(found).toBeInTheDocument();
      return found!;
    });
    fireEvent.click(alert.querySelector<HTMLButtonElement>("[data-inline-status-trigger]")!);
    const resend = await waitFor(() => {
      const button = document.getElementById("group-send-updated");
      expect(button).toBeInTheDocument();
      return button!;
    });
    expect(resend).not.toHaveAttribute("aria-disabled", "true");
    vi.mocked(bridge.save_draft).mockImplementationOnce(async (input) => {
      await new Promise<void>((resolve) => { releaseSave = resolve; });
      return save(input);
    });
    const send = await sendButton();
    fireEvent.click(send);
    await waitFor(() => expect(document.getElementById("group-send-updated")).toHaveAttribute("aria-disabled", "true"));
    const savesBeforeResendClick = vi.mocked(bridge.save_draft).mock.calls.length;
    fireEvent.click(document.getElementById("group-send-updated")!);
    await act(async () => { releaseSave(); });
    await waitFor(() => expect(sendDraft).toHaveBeenCalledTimes(2));
    expect(vi.mocked(bridge.save_draft).mock.calls.length).toBe(savesBeforeResendClick);
    expect(sentAt(sendDraft, 1)).toMatchObject({ recipientIds: members, expectedMemberRevision: "4" });
    await act(async () => { releaseSend(); });
  });

  it("retries via the main Send button with both the reviewed member revision and updated recipients", async () => {
    useSnapshot([groupConversation()]);
    const members = [...MEMBERS, "+15555550123"];
    const refusal: SendResultView = { accepted: false, status: "failed-before-submit", reason: "members_changed", group: { members, memberRevision: "4" } };
    const sendDraft = vi.spyOn(bridge, "send_draft").mockResolvedValueOnce(refusal).mockResolvedValue({ accepted: true, status: "submitted", revision: "3" });
    render(<App />);
    await typeText("Keep me");
    fireEvent.click(await sendButton());
    await waitFor(() => expect(document.getElementById("composer-group-changed")).toBeInTheDocument());

    fireEvent.click(await sendButton());
    await waitFor(() => expect(sendDraft).toHaveBeenCalledTimes(2));
    expect(sentAt(sendDraft, 1)).toMatchObject({ recipientIds: members, expectedMemberRevision: "4" });
    const saveIndex = vi.mocked(bridge.save_draft).mock.calls.findIndex(([input]) => JSON.stringify(input.recipientIds) === JSON.stringify(members));
    expect(saveIndex).toBeGreaterThanOrEqual(0);
    expect(vi.mocked(bridge.save_draft).mock.invocationCallOrder[saveIndex]).toBeLessThan(sendDraft.mock.invocationCallOrder[1]);
  });

  it("clears draft recipientIds after a successful linked-group send so the next send does not carry stale recipients", async () => {
    useSnapshot([groupConversation()]);
    const members = [...MEMBERS, "+15555550123"];
    const refusal: SendResultView = { accepted: false, status: "failed-before-submit", reason: "members_changed", group: { members, memberRevision: "4" } };
    const sendDraft = vi.spyOn(bridge, "send_draft")
      .mockResolvedValueOnce(refusal)
      .mockResolvedValueOnce({ accepted: true, status: "submitted", revision: "4" })
      .mockResolvedValueOnce({ accepted: true, status: "submitted", revision: "6" });
    render(<App />);
    await typeText("First");
    fireEvent.click(await sendButton());
    await waitFor(() => expect(document.getElementById("composer-group-changed")).toBeInTheDocument());

    fireEvent.click(await sendButton());
    await waitFor(() => expect(sendDraft).toHaveBeenCalledTimes(2));
    expect(sentAt(sendDraft, 1)).toMatchObject({ recipientIds: members, expectedMemberRevision: "4" });

    await typeText("Second");
    fireEvent.click(await sendButton());
    await waitFor(() => expect(sendDraft).toHaveBeenCalledTimes(3));
    expect(sentAt(sendDraft, 2)).toMatchObject({ text: "Second", recipientIds: [] });
  });

  it("adopts a newer draft revision returned on a members-changed refusal before retrying", async () => {
    useSnapshot([groupConversation()]);
    const refusal: SendResultView = {
      accepted: false,
      status: "failed-before-submit",
      reason: "members_changed",
      revision: "9",
    };
    const sendDraft = vi.spyOn(bridge, "send_draft")
      .mockResolvedValueOnce(refusal)
      .mockResolvedValueOnce({ accepted: true, status: "submitted", revision: "10" });
    render(<App />);
    await typeText("Keep me");
    fireEvent.click(await sendButton());
    await waitFor(() => expect(document.getElementById("composer-group-changed")).toBeInTheDocument());

    fireEvent.click(await sendButton());
    await waitFor(() => expect(sendDraft).toHaveBeenCalledTimes(2));
    expect(sentAt(sendDraft, 1)).toMatchObject({ expectedRevision: "9" });
  });

  it("preserves an active members-changed notice when a preflight check fails", async () => {
    useSnapshot([groupConversation()]);
    let notify = () => {};
    vi.mocked(bridge.subscribe).mockImplementation((listener) => { notify = listener; return () => {}; });
    const members = [...MEMBERS, "+15555550123"];
    const refusal: SendResultView = { accepted: false, status: "failed-before-submit", reason: "members_changed", group: { members, memberRevision: "4" } };
    const sendDraft = vi.spyOn(bridge, "send_draft").mockResolvedValueOnce(refusal);
    render(<App />);
    await typeText("Keep me");
    fireEvent.click(await sendButton());
    const alert = await waitFor(() => {
      const found = document.getElementById("composer-group-changed");
      expect(found).toBeInTheDocument();
      return found!;
    });

    snapshot = { ...snapshot, gateways: [] };
    await act(async () => { notify(); });
    fireEvent.click(alert.querySelector<HTMLButtonElement>("[data-inline-status-trigger]")!);
    fireEvent.click(await waitFor(() => {
      const button = document.getElementById("group-send-updated");
      expect(button).toBeInTheDocument();
      return button!;
    }));

    await waitFor(() => expect(screen.getByText(/Not sent:/)).toBeInTheDocument());
    expect(sendDraft).toHaveBeenCalledTimes(1);
    expect(document.getElementById("composer-group-changed")).toBeInTheDocument();
  });

  it("shows the wrong-phone refusal without an action and keeps the draft", async () => {
    useSnapshot([groupConversation()]);
    snapshot.gateways.push({ ...snapshot.gateways[0], id: "other-phone", name: "Pixel 7" });
    const sendDraft = vi.spyOn(bridge, "send_draft").mockRejectedValue({ code: "group-route-not-owner", message: "choose Pixel 7 to message this group." });
    render(<App />);
    const textarea = await typeText("Keep me");
    fireEvent.click(await sendButton());

    const notice = await screen.findByText("Not sent: choose Pixel 7 to message this group.");
    const status = notice.closest("[role='alert']");
    expect(status).toBeInTheDocument();
    expect(status).toHaveAttribute("data-tone", "error");
    expect(document.getElementById("draft-notice-action")).toBeNull();
    expect(textarea).toHaveValue("Keep me");
    expect(sendDraft).toHaveBeenCalledTimes(1);
    fireEvent.click(screen.getByRole("combobox", { name: "Phone" }));
    fireEvent.click(screen.getByRole("option", { name: /Pixel 7/ }));
    await waitFor(() => expect(screen.queryByText("Not sent: choose Pixel 7 to message this group.")).not.toBeInTheDocument());
    expect(textarea).toHaveValue("Keep me");
  });

  it("keeps other send notices when choosing a phone", async () => {
    useSnapshot([groupConversation()]);
    snapshot.gateways.push({ ...snapshot.gateways[0], id: "other-phone", name: "Pixel 7" });
    vi.spyOn(bridge, "send_draft").mockRejectedValue({ code: "draft-sync-rejected" });
    render(<App />);
    await typeText("Keep me");
    fireEvent.click(await sendButton());
    const notice = await screen.findByText("Not sent: the server rejected this draft.");
    fireEvent.click(screen.getByRole("combobox", { name: "Phone" }));
    fireEvent.click(screen.getByRole("option", { name: /Pixel 7/ }));
    expect(notice).toBeInTheDocument();
  });

  it("saves reviewed members before resending", async () => {
    useSnapshot([groupConversation()]);
    const members = [...MEMBERS, "+15555550123"];
    const refusal: SendResultView = { accepted: false, status: "failed-before-submit", reason: "members_changed", group: { members, memberRevision: "4" } };
    const sendDraft = vi.spyOn(bridge, "send_draft").mockResolvedValueOnce(refusal).mockResolvedValue({ accepted: true, status: "submitted", revision: "2" });
    render(<App />);
    await typeText("Keep me");
    fireEvent.click(await sendButton());
    const alert = await waitFor(() => {
      const found = document.getElementById("composer-group-changed");
      expect(found).toBeInTheDocument();
      return found!;
    });
    fireEvent.click(alert.querySelector<HTMLButtonElement>("[data-inline-status-trigger]")!);
    fireEvent.click(await waitFor(() => {
      const button = document.getElementById("group-send-updated");
      expect(button).toBeInTheDocument();
      return button!;
    }));
    await waitFor(() => expect(sendDraft).toHaveBeenCalledTimes(2));
    expect(sentAt(sendDraft, 1)).toMatchObject({ recipientIds: members, expectedMemberRevision: "4" });
    const saveIndex = vi.mocked(bridge.save_draft).mock.calls.findIndex(([input]) => JSON.stringify(input.recipientIds) === JSON.stringify(members));
    expect(saveIndex).toBeGreaterThanOrEqual(0);
    expect(vi.mocked(bridge.save_draft).mock.invocationCallOrder[saveIndex]).toBeLessThan(sendDraft.mock.invocationCallOrder[1]);
  });

  it("keeps a members-changed draft, shows the new list, and resends only when asked", async () => {
    useSnapshot([groupConversation()]);
    const refusal: SendResultView = { accepted: false, status: "failed-before-submit", reason: "members_changed", group: { members: [...MEMBERS, "+15555550123"], memberRevision: "4" } };
    const sendDraft = vi.spyOn(bridge, "send_draft").mockResolvedValueOnce(refusal).mockResolvedValue({ accepted: true, status: "submitted", revision: "2" });
    render(<App />);
    const textarea = await typeText("Keep me");
    fireEvent.click(await sendButton());

    const alert = await waitFor(() => {
      const found = document.getElementById("composer-group-changed");
      expect(found).toHaveAttribute("role", "alert");
      return found!;
    });
    expect(alert).toHaveTextContent(peppyCopy.composer_status_group_changed);
    fireEvent.click(alert.querySelector<HTMLButtonElement>("[data-inline-status-trigger]")!);
    await waitFor(() => expect(document.querySelector("[data-inline-status-popover]")).toHaveTextContent("Now in this group:"));
    expect(textarea).toHaveValue("Keep me");
    expect(sendDraft).toHaveBeenCalledTimes(1);

    fireEvent.click(document.getElementById("group-send-updated")!);
    await waitFor(() => expect(sendDraft).toHaveBeenCalledTimes(2));
    expect(sentAt(sendDraft, 1)).toMatchObject({ expectedMemberRevision: "4" });
  });

  it("uses generic text and does not invent a revision when the refusal carries no metadata yet", async () => {
    useSnapshot([groupConversation()]);
    vi.spyOn(bridge, "send_draft").mockResolvedValue({ accepted: false, status: "failed-before-submit", reason: "members_changed" });
    render(<App />);
    await typeText("Generic");
    fireEvent.click(await sendButton());

    const alert = await waitFor(() => {
      const found = document.getElementById("composer-group-changed");
      expect(found).toBeInTheDocument();
      return found!;
    });
    expect(alert).toHaveTextContent(peppyCopy.composer_status_group_changed);
  });

  it("asks before creating the group again after an unknown create outcome", async () => {
    useSnapshot([newGroupConversation()], { recipientIds: MEMBERS });
    const sendDraft = vi.spyOn(bridge, "send_draft")
      .mockResolvedValueOnce({ accepted: false, status: "unknown", reason: "create_unconfirmed" })
      .mockResolvedValue({ accepted: true, status: "submitted", revision: "2" });
    render(<App />);
    await typeText("Create this");
    fireEvent.click(await sendButton());

    fireEvent.click(await waitFor(() => {
      const again = document.getElementById("group-create-again");
      expect(again).toBeInTheDocument();
      return again!;
    }));
    expect(sentAt(sendDraft, 0)).not.toHaveProperty("groupCreateConfirmDuplicate");
    fireEvent.click((await screen.findByRole("alertdialog")).querySelector<HTMLButtonElement>("[data-inline-status-tone='warning']")!);
    await waitFor(() => expect(sendDraft).toHaveBeenCalledTimes(2));
    expect(sentAt(sendDraft, 1)).toMatchObject({ groupCreateConfirmDuplicate: true });
  });

  it("tells the user once that the group was sent as MMS when no RCS group could be made", async () => {
    useSnapshot([newGroupConversation()], { recipientIds: MEMBERS });
    vi.spyOn(bridge, "send_draft").mockResolvedValue({ accepted: true, status: "submitted", reason: "create_not_rcs", revision: "2" });
    render(<App />);
    await typeText("Hello");
    fireEvent.click(await sendButton());
    await waitFor(() => expect(document.getElementById("composer-group-create-not-rcs")).toBeInTheDocument());
    expect(document.getElementById("composer-group-create-not-rcs")).toHaveAttribute("data-group-create", "not-rcs");
  });

  it("shows the update-required notice and keeps the draft", async () => {
    useSnapshot([groupConversation()]);
    vi.spyOn(bridge, "send_draft").mockResolvedValue({ accepted: false, status: "failed-before-submit", reason: "update_required" });
    render(<App />);
    const textarea = await typeText("Update first");
    fireEvent.click(await sendButton());
    await waitFor(() => expect(document.getElementById("composer-group-update-required")).toBeInTheDocument());
    expect(textarea).toHaveValue("Update first");
  });

  it("copies a refused timeline message back into the composer without sending it", async () => {
    useSnapshot([groupConversation({ messages: [message({ id: "message-refused", sender: "self", senderAddress: undefined, body: "Please resend", status: "failed-before-submit", groupHint: "members_changed" })] })]);
    const sendDraft = vi.spyOn(bridge, "send_draft");
    render(<App />);
    fireEvent.click(await waitFor(() => {
      const edit = document.getElementById("group-message-edit-message-refused");
      expect(edit).toBeInTheDocument();
      return edit!;
    }));

    expect(await screen.findByRole<HTMLTextAreaElement>("textbox", { name: "Message" })).toHaveValue("Please resend");
    expect(sendDraft).not.toHaveBeenCalled();
    expect(document.getElementById("composer-group-changed")).toBeInTheDocument();
  });

  it("puts an unconfirmed create back in the composer behind its confirmation, and sends only on that confirmation", async () => {
    useSnapshot([groupConversation({ messages: [message({ id: "message-unknown", sender: "self", senderAddress: undefined, body: "Hello team", status: "unknown", groupHint: "create_unknown" })] })]);
    const sendDraft = vi.spyOn(bridge, "send_draft").mockResolvedValue({ accepted: true, status: "queued-local", revision: "2" });
    render(<App />);
    fireEvent.click(await waitFor(() => {
      const again = document.getElementById("group-message-create-again-message-unknown");
      expect(again).toBeInTheDocument();
      return again!;
    }));

    expect(await screen.findByRole<HTMLTextAreaElement>("textbox", { name: "Message" })).toHaveValue("Hello team");
    expect(sendDraft).not.toHaveBeenCalled();
    fireEvent.click(document.getElementById("group-create-again")!);
    fireEvent.click((await screen.findByRole("alertdialog")).querySelector<HTMLButtonElement>("[data-inline-status-tone='warning']")!);
    await waitFor(() => expect(sendDraft).toHaveBeenCalledWith(expect.objectContaining({ groupCreateConfirmDuplicate: true })));
  });

  it("shows the update-required and withdrawn message hints as informational text", async () => {
    useSnapshot([groupConversation({ messages: [
      message({ id: "message-update", sender: "self", senderAddress: undefined, body: "Old", status: "failed-before-submit", groupHint: "update_required" }),
      message({ id: "message-withdrawn", sender: "self", senderAddress: undefined, body: "Gone", status: "failed-before-submit", groupHint: "withdrawn" }),
    ] })]);
    render(<App />);
    await waitFor(() => expect(document.querySelector("[data-hint='group-update-required']")).toHaveTextContent(peppyCopy.group_update_required));
    expect(document.querySelector("[data-hint='group-withdrawn']")).toHaveTextContent(peppyCopy.group_withdrawn_notice);
  });
});

describe("withdrawn groups", () => {
  it("is read-only and offers a new group MMS draft to the same people", async () => {
    useSnapshot([groupConversation({ group: group({ state: "withdrawn", name: "Old crew" }) })]);
    const sendDraft = vi.spyOn(bridge, "send_draft");
    render(<App />);
    const textarea = await screen.findByRole<HTMLTextAreaElement>("textbox", { name: "Message" });
    expect(textarea).toHaveAttribute("readonly");
    expect(document.getElementById("unavailable-hint")).toHaveTextContent(peppyCopy.composer_status_group_left);
    expect(document.getElementById("conversation-rcs-badge")).toBeNull();
    expect(document.getElementById("conversation-mms-badge")).toBeNull();
    expect(document.getElementById("conversation-rcs-notice")).toHaveAttribute("data-rcs-notice", "group-left");
    expect(document.getElementById("unavailable-hint")).toBeInTheDocument();

    fireEvent.click(document.getElementById("group-start-new-mms")!);
    await waitFor(() => expect(document.getElementById("new-group-name")).toBeInTheDocument());
    expect(sendDraft).not.toHaveBeenCalled();
  });
});

describe("timeline notices", () => {
  it("places core notices between the messages around their time", async () => {
    useSnapshot([groupConversation({
      messages: [
        message({ id: "message-before", body: "before", timestamp: "1000" }),
        message({ id: "message-after", body: "after", timestamp: "3000" }),
      ],
      group: group({ name: "Weekend crew", notices: [{ kind: "added", member: MEMBERS[1], atMs: "2000" }, { kind: "renamed", name: "Weekend crew 2", atMs: "2500" }] }),
    })]);
    render(<App />);

    const notice = await waitFor(() => {
      const found = document.querySelector<HTMLElement>(`[data-group-notice="added"]`);
      expect(found).toBeInTheDocument();
      return found!;
    });
    expect(notice).toHaveClass("timeline-notice");
    expect(notice).toHaveTextContent(" was added");
    const before = document.querySelector('[data-message-id="message-before"]')!;
    const after = document.querySelector('[data-message-id="message-after"]')!;
    expect(before.compareDocumentPosition(notice) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    expect(notice.compareDocumentPosition(after) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    expect(document.querySelector('[data-group-notice="name"]')).toHaveTextContent("Name changed to Weekend crew 2");
  });
});

describe("typing in groups", () => {
  it("does not send typing for a paused group", async () => {
    useSnapshot([groupConversation({ group: group({ state: "paused", name: "Weekend crew" }) })]);
    const sendTyping = vi.spyOn(bridge, "send_typing").mockResolvedValue();
    render(<App />);
    const textarea = await screen.findByRole("textbox", { name: "Message" });
    sendTyping.mockClear();
    fireEvent.change(textarea, { target: { value: "hello" } });
    expect(sendTyping).not.toHaveBeenCalled();
  });

  it("sends typing for a live group", async () => {
    useSnapshot([groupConversation()]);
    const sendTyping = vi.spyOn(bridge, "send_typing").mockResolvedValue();
    render(<App />);
    const textarea = await screen.findByRole("textbox", { name: "Message" });
    sendTyping.mockClear();
    fireEvent.change(textarea, { target: { value: "hello" } });
    expect(sendTyping).toHaveBeenCalledWith({ conversationId: GROUP_ID, state: "started" });
  });

  it.each([
    [[MEMBERS[0]], / is typing$/],
    [MEMBERS, / are typing$/],
  ])("attributes typing to the members who are typing (%#)", async (participants, pattern) => {
    useSnapshot([groupConversation({ messages: [message({ id: "typing-message" })] })]);
    let receive: (signal: TypingSignal) => void = () => undefined;
    vi.spyOn(bridge, "subscribe_typing").mockImplementation((listener) => {
      receive = listener;
      return () => undefined;
    });
    render(<App />);
    await screen.findByRole("textbox", { name: "Message" });
    for (const participant of participants) act(() => receive({ conversationId: GROUP_ID, state: "started", participant }));

    expect(document.getElementById("typing-indicator")).toHaveAttribute("data-typing-row");
    expect(document.getElementById("typing-indicator")).toHaveAttribute("data-typing-count", String(participants.length));
    expect(document.getElementById("typing-indicator-label")!.textContent).toMatch(pattern);
    if (participants.length === 1) expect(document.querySelector(`[data-sender-avatar="${participants[0]}"]`)).toBeInTheDocument();
    else expect(document.querySelector("#typing-indicator [data-typing-bubble]")).not.toHaveAttribute("data-peppy-tone");
  });

  it.each([
    ["an empty group thread", groupConversation()],
    ["a group the reader left", groupConversation({ messages: [message({ id: "withdrawn-message" })], group: group({ state: "withdrawn", name: "Weekend crew" }) })],
  ])("suppresses the typing row for %s", async (_name, conversation) => {
    useSnapshot([conversation]);
    let receive: (signal: TypingSignal) => void = () => undefined;
    vi.spyOn(bridge, "subscribe_typing").mockImplementation((listener) => {
      receive = listener;
      return () => undefined;
    });
    render(<App />);
    await screen.findByRole("textbox", { name: "Message" });
    act(() => receive({ conversationId: GROUP_ID, state: "started", participant: MEMBERS[0] }));

    expect(document.getElementById("typing-indicator")).toBeNull();
  });
});
