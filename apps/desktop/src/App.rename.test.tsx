import "@testing-library/jest-dom/vitest";
import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { ConversationView, GroupView } from "@peppy/desktop-ui/bridge-contracts";
import { App } from "./App";
import { bridge, type DesktopSnapshot } from "./bridge/bridge";
import { groupNameChangeUnavailableText, normalizeConversationInput } from "./group/groupNameChangeCopy";
import { cleanupAppTest, resetAppStorage } from "./test-support/appSetup";
import { createHost, installAppHost, MMS_SIM } from "./test-support/appHost";
import { conversationWireDefaults } from "./test-support/conversationWireDefaults";

type Host = ReturnType<typeof createHost>;

const GROUP = "conv-rename-group";
const DIRECT = "conv-rename-direct";
const GATEWAY = "gw-phone";
const ALEX = "+12025550142";
const SAM = "+12025550199";

let host: Host;
let listeners: Parameters<typeof installAppHost>[1];

describe("conversation rename normalization", () => {
  it("turns tabs and line breaks into spaces before removing control characters", () => {
    expect(normalizeConversationInput("  One\tTwo\nThree\rFour\u0000\u200b  ")).toBe("One Two Three Four");
  });
});

/** Re-reads the host's snapshot, as the native hint does. */
const broadcast = () => act(() => {
  for (const listener of [...listeners.hintListeners]) listener();
});

/** Overlays fields on every snapshot the App loads: writes-paused and the phone's link health are not host fields. */
function patchSnapshot(patch: Partial<DesktopSnapshot>) {
  const load = vi.mocked(bridge.load_state).getMockImplementation()!;
  vi.mocked(bridge.load_state).mockImplementation(async (id) => ({ ...(await load(id)), ...patch }));
}

function seedGroup(group: Partial<GroupView> = {}, conversation: Partial<ConversationView> = {}) {
  host.conversations.unshift({
    ...conversationWireDefaults,
    id: GROUP,
    name: "Weekend crew",
    preview: "Saturday works",
    unread: 0,
    participants: [ALEX, SAM],
    messages: [{ id: "message-group-1", revision: "1", sender: "other", senderAddress: ALEX, body: "Plans for Saturday?", timestamp: "1000", transport: "rcs", attachments: [] }],
    group: { name: "Weekend crew", members: [ALEX, SAM], state: "live", memberRevision: "3", canCreate: false, createNeedsConfirmation: false, canChangeMembers: false, canChangeName: true, memberChanges: [], memberChangeSettling: false, notices: [], ...group },
    ...conversation,
  } as ConversationView);
  host.drafts.set(GROUP, { id: `draft-${GROUP}`, conversationId: GROUP, text: "", recipientIds: [], attachmentIds: [], gatewayId: GATEWAY, simId: "sim-2", revision: "1" } as Parameters<Host["drafts"]["set"]>[1]);
}

function seedDirect(conversation: Partial<ConversationView> = {}) {
  host.conversations.unshift({
    ...conversationWireDefaults,
    id: DIRECT,
    name: "Alex Rivera",
    preview: "Hi",
    unread: 0,
    participants: [ALEX],
    messages: [{ id: "message-direct-1", revision: "1", sender: "other", senderAddress: ALEX, body: "Hi there", timestamp: "1000", transport: "sms", attachments: [] }],
    ...conversation,
  } as ConversationView);
}

const groupView = () => host.groupOf(GROUP)!;
const headerTitle = () => document.querySelector("[data-header-title]")?.textContent;
const announcement = () => document.getElementById("conversation-rename-announcer")?.textContent ?? "";
const alertText = () => document.getElementById("conversation-rename-alert")?.textContent ?? "";
const renameInput = () => document.getElementById("conversation-rename-input") as HTMLInputElement | null;
const inlineRenameAlert = () => document.querySelector('#conversation-rename-hint[data-rename-error="true"][role="alert"]');

/** Records each status announcement the live region adds, in order. */
function recordAnnouncements() {
  const announcer = document.getElementById("conversation-rename-announcer")!;
  const texts: string[] = [];
  const observer = new MutationObserver((records) => {
    for (const record of records) {
      record.addedNodes.forEach((node) => { if (node.textContent) texts.push(node.textContent); });
    }
  });
  observer.observe(announcer, { childList: true });
  return { texts, stop: () => observer.disconnect() };
}

/** Waits for the request's follow-up refresh to run after its response resolved, then lets its continuation finish. */
async function waitForRequestSettled(loadCallsBefore: number) {
  await waitFor(() => expect(vi.mocked(bridge.load_state).mock.calls.length).toBeGreaterThan(loadCallsBefore));
  await act(async () => { await new Promise((resolve) => setTimeout(resolve, 0)); });
}

/** Holds the bridge's group rename response until the returned function is called. */
function holdRequestResolution(): () => void {
  const original = vi.mocked(bridge.request_group_name_change).getMockImplementation()!;
  let release!: () => void;
  const gate = new Promise<void>((resolve) => { release = resolve; });
  vi.mocked(bridge.request_group_name_change).mockImplementation(async (input) => {
    const result = await original(input);
    await gate;
    return result;
  });
  return release;
}

/** The sidebar row whose displayed title is `title`; waits for the list to show it. */
async function rowFor(title: string): Promise<HTMLElement> {
  return waitFor(() => {
    const row = Array.from(document.querySelectorAll<HTMLElement>(".conversation-row")).find((candidate) => candidate.querySelector("[data-conversation-name]")?.textContent === title);
    if (!row) throw new Error(`no row titled ${title}`);
    return row;
  });
}

/** Opens the row menu of the row titled `title`. */
async function openRowMenu(title: string) {
  const row = await rowFor(title);
  fireEvent.click(row.querySelector<HTMLButtonElement>('button[aria-label^="More actions for"]')!);
  return screen.getByRole("menu");
}

async function openEdit(title: string, action: "Rename for me" | RegExp) {
  const menu = await openRowMenu(title);
  fireEvent.click(within(menu).getByRole("menuitem", { name: action }));
  return waitFor(() => {
    const input = renameInput();
    expect(input).toBeInTheDocument();
    return input!;
  });
}

/** Renames a conversation for me: opens the menu, types the value, and commits with Enter. */
async function renameForMe(title: string, value: string) {
  const input = await openEdit(title, "Rename for me");
  fireEvent.change(input, { target: { value } });
  fireEvent.keyDown(input, { key: "Enter" });
}

async function openDetails() {
  const button = await waitFor(() => {
    const found = document.getElementById("header-group-details");
    expect(found).toBeInTheDocument();
    return found!;
  });
  fireEvent.click(button);
  return waitFor(() => {
    const dialog = document.getElementById("group-details-dialog");
    expect(dialog).toBeInTheDocument();
    return dialog!;
  });
}

beforeEach(() => {
  resetAppStorage();
  vi.restoreAllMocks();
  host = createHost();
  host.gateways = [MMS_SIM];
  listeners = {
    lifecycle: () => {},
    lifecycleFinished: () => {},
    subscribe: () => {},
    drafts: () => {},
    lifecycleDispose: () => {},
    lifecycleFinishedDispose: () => {},
    draftDispose: () => {},
    hintListeners: new Set(),
  };
  installAppHost(host, listeners);
});

afterEach(() => {
  cleanupAppTest();
});

describe("rename for me", () => {
  it("saves a 1:1 nickname, keeps the original name and the avatar, and updates the title", async () => {
    seedDirect();
    render(<App />);
    const original = await waitFor(() => {
      expect(headerTitle()).toBe("Alex Rivera");
      return headerTitle()!;
    });
    const avatarBefore = (await rowFor(original)).querySelector("[data-avatar-color]")?.outerHTML;

    await renameForMe(original, "Bestie");

    await waitFor(() => expect(headerTitle()).toBe("Bestie"));
    expect(bridge.set_conversation_nickname).toHaveBeenCalledWith(DIRECT, "Bestie");
    const renamedRow = await rowFor("Bestie");
    expect(renamedRow.querySelector("[data-avatar-color]")?.outerHTML).toBe(avatarBefore);
    const participants = document.querySelector("[data-conversation-participants]");
    expect(participants).toHaveAttribute("data-has-original-name", "true");
    expect(participants?.querySelector("[data-conversation-original-name]")).toHaveTextContent(original);
    expect(announcement()).toBe("Name saved");
  });

  it("shows the original group name and a member count with no separator when a group is nicknamed", async () => {
    seedGroup({}, { nickname: "Crew" });
    render(<App />);
    await waitFor(() => expect(headerTitle()).toBe("Crew"));
    const participants = document.querySelector("[data-conversation-participants]")!;
    expect(participants.querySelector("[data-conversation-original-name]")).toHaveTextContent("Weekend crew");
    expect(participants.querySelector("[data-conversation-member-count]")).toHaveTextContent("3 people");
    expect(participants.textContent).not.toMatch(/[·•|—]/);
  });

  it("clears the nickname when the input is emptied and announces the original name", async () => {
    seedGroup({}, { nickname: "Crew" });
    render(<App />);
    await waitFor(() => expect(headerTitle()).toBe("Crew"));

    await renameForMe("Crew", "");

    await waitFor(() => expect(headerTitle()).toBe("Weekend crew"));
    expect(bridge.set_conversation_nickname).toHaveBeenCalledWith(GROUP, null);
    expect(announcement()).toBe("Showing original name");
  });

  it("sends null when the typed name matches the original name", async () => {
    seedGroup({}, { nickname: "Crew" });
    render(<App />);
    await waitFor(() => expect(headerTitle()).toBe("Crew"));

    await renameForMe("Crew", "Weekend crew");

    await waitFor(() => expect(bridge.set_conversation_nickname).toHaveBeenCalledWith(GROUP, null));
    await waitFor(() => expect(headerTitle()).toBe("Weekend crew"));
  });

  it("normalizes tabs and line breaks before saving", async () => {
    seedGroup();
    render(<App />);
    await waitFor(() => expect(headerTitle()).toBe("Weekend crew"));

    await renameForMe("Weekend crew", "  Mom \n Home  ");

    await waitFor(() => expect(bridge.set_conversation_nickname).toHaveBeenCalledWith(GROUP, "Mom Home"));
  });

  it("uses the row menu's Use original name to clear the nickname", async () => {
    seedGroup({}, { nickname: "Crew" });
    render(<App />);
    await waitFor(() => expect(headerTitle()).toBe("Crew"));

    const menu = await openRowMenu("Crew");
    fireEvent.click(within(menu).getByRole("menuitem", { name: "Use original name" }));

    await waitFor(() => expect(bridge.set_conversation_nickname).toHaveBeenCalledWith(GROUP, null));
    await waitFor(() => expect(headerTitle()).toBe("Weekend crew"));
    expect(announcement()).toBe("Showing original name");
  });

  it("uses the group details dialog's Use original name to clear the nickname", async () => {
    seedGroup({}, { nickname: "Crew" });
    render(<App />);
    await waitFor(() => expect(headerTitle()).toBe("Crew"));
    await openDetails();

    fireEvent.click(document.getElementById("group-details-use-original-name")!);

    await waitFor(() => expect(bridge.set_conversation_nickname).toHaveBeenCalledWith(GROUP, null));
    await waitFor(() => expect(document.getElementById("group-name-change-status")?.textContent).toBe("Showing original name"));
    expect(announcement()).toBe("");
    await waitFor(() => expect(document.getElementById("group-details-rename-trigger")).toHaveFocus());
  });
});

describe("rename for everyone", () => {
  it("offers Rename for everyone ahead of Rename for me on a live RCS group that can change its name", async () => {
    seedGroup();
    render(<App />);
    await waitFor(() => expect(headerTitle()).toBe("Weekend crew"));
    const labels = within(await openRowMenu("Weekend crew")).getAllByRole("menuitem").map((item) => item.textContent ?? "");
    const everyone = labels.findIndex((label) => label.includes("Rename for everyone"));
    expect(everyone).toBeGreaterThanOrEqual(0);
    expect(everyone).toBeLessThan(labels.findIndex((label) => label.includes("Rename for me")));
    expect(screen.getByRole("menuitem", { name: /Rename for everyone/ })).not.toHaveAttribute("aria-disabled", "true");
  });

  it.each([
    ["paused", () => seedGroup({ canChangeName: false, nameChangeUnavailableReason: "paused" })],
    ["needs_phone_update", () => seedGroup({ canChangeName: false, nameChangeUnavailableReason: "needs_phone_update" })],
    ["offline", () => seedGroup({ canChangeName: false, nameChangeUnavailableReason: "offline" })],
    ["busy", () => seedGroup({ canChangeName: false, nameChangeUnavailableReason: "busy" })],
    ["writesPaused", () => {
      seedGroup();
      patchSnapshot({ writesPaused: true });
    }],
    ["groupLinkUnhealthy", () => {
      seedGroup();
      patchSnapshot({
        rcsStatus: {
          gateways: [{ gatewayId: GATEWAY, state: "unlinked", current: true, available: true, healthy: false, phoneResponsive: false, observedAtMs: "1", capabilityRevision: "1" }],
          eligibilities: [],
        },
      });
    }],
  ])("disables Rename for everyone with its reason when %s", async (_reason, prepare) => {
    prepare();
    render(<App />);
    await waitFor(() => expect(headerTitle()).toBe("Weekend crew"));
    const menu = await openRowMenu("Weekend crew");
    const everyone = within(menu).getByRole("menuitem", { name: /Rename for everyone/ });
    expect(everyone).toHaveAttribute("aria-disabled", "true");
    expect(menu.querySelector("[data-action-menu-note]")?.textContent).toBeTruthy();
  });

  it("stays in edit with an invalid field when the name is empty", async () => {
    seedGroup();
    render(<App />);
    await waitFor(() => expect(headerTitle()).toBe("Weekend crew"));
    const input = await openEdit("Weekend crew", /Rename for everyone/);

    fireEvent.change(input, { target: { value: "   " } });
    fireEvent.keyDown(input, { key: "Enter" });

    await waitFor(() => expect(renameInput()).toHaveAttribute("aria-invalid", "true"));
    expect(screen.getByText("Enter a group name")).toBeInTheDocument();
    expect(inlineRenameAlert()).toHaveTextContent("Enter a group name");
    expect(alertText()).toBe("");
    expect(bridge.request_group_name_change).not.toHaveBeenCalled();
  });

  it("exits edit without a request when the name is unchanged", async () => {
    seedGroup();
    render(<App />);
    await waitFor(() => expect(headerTitle()).toBe("Weekend crew"));
    const input = await openEdit("Weekend crew", /Rename for everyone/);

    fireEvent.change(input, { target: { value: "Weekend crew" } });
    fireEvent.keyDown(input, { key: "Enter" });

    await waitFor(() => expect(renameInput()).toBeNull());
    expect(bridge.request_group_name_change).not.toHaveBeenCalled();
  });

  it("cancels on Escape and announces that the name did not change", async () => {
    seedGroup();
    render(<App />);
    await waitFor(() => expect(headerTitle()).toBe("Weekend crew"));
    const input = await openEdit("Weekend crew", /Rename for everyone/);

    fireEvent.change(input, { target: { value: "Study group" } });
    fireEvent.keyDown(input, { key: "Escape" });

    await waitFor(() => expect(renameInput()).toBeNull());
    expect(announcement()).toBe("Group name not changed");
    expect(bridge.request_group_name_change).not.toHaveBeenCalled();
  });

  it("requests the rename, shows it pending on the row, and announces the result", async () => {
    seedGroup();
    render(<App />);
    await waitFor(() => expect(headerTitle()).toBe("Weekend crew"));
    const input = await openEdit("Weekend crew", /Rename for everyone/);

    fireEvent.change(input, { target: { value: "Study group" } });
    fireEvent.keyDown(input, { key: "Enter" });

    await waitFor(() => expect(bridge.request_group_name_change).toHaveBeenCalledWith({ conversationId: GROUP, name: "Study group" }));
    await waitFor(() => expect(announcement()).toBe("Renaming group"));
    await waitFor(() => expect(document.querySelector('[data-conversation-pending="rename"]')).toBeInTheDocument());

    act(() => host.settleGroupNameChange(groupView().nameChange!.requestId, "done"));
    broadcast();

    await waitFor(() => expect(headerTitle()).toBe("Study group"));
    expect(announcement()).toBe("Group renamed for everyone");
  });

  it("announces the nickname that still applies once a nicknamed group is renamed", async () => {
    seedGroup({}, { nickname: "Crew" });
    render(<App />);
    await waitFor(() => expect(headerTitle()).toBe("Crew"));
    const input = await openEdit("Crew", /Rename for everyone/);

    fireEvent.change(input, { target: { value: "Study group" } });
    fireEvent.keyDown(input, { key: "Enter" });
    await waitFor(() => expect(bridge.request_group_name_change).toHaveBeenCalledWith({ conversationId: GROUP, name: "Study group" }));

    act(() => host.settleGroupNameChange(groupView().nameChange!.requestId, "done"));
    broadcast();

    await waitFor(() => expect(announcement()).toBe("Group renamed for everyone. You still see Crew."));
  });

  it("announces Renaming group once when the sending snapshot lands before the request resolves", async () => {
    seedGroup();
    render(<App />);
    await waitFor(() => expect(headerTitle()).toBe("Weekend crew"));
    const release = holdRequestResolution();
    const input = await openEdit("Weekend crew", /Rename for everyone/);
    fireEvent.change(input, { target: { value: "Study group" } });
    fireEvent.keyDown(input, { key: "Enter" });
    await waitFor(() => expect(groupView().nameChange?.state).toBe("sending"));
    broadcast();
    await waitFor(() => expect(announcement()).toBe("Renaming group"));

    const recorded = recordAnnouncements();
    const loadCalls = vi.mocked(bridge.load_state).mock.calls.length;
    release();
    await waitForRequestSettled(loadCalls);
    recorded.stop();

    expect(recorded.texts).toEqual([]);
    expect(announcement()).toBe("Renaming group");
  });

  it("keeps the completed rename announcement when the request resolves after the snapshot", async () => {
    seedGroup();
    render(<App />);
    await waitFor(() => expect(headerTitle()).toBe("Weekend crew"));
    const release = holdRequestResolution();
    const input = await openEdit("Weekend crew", /Rename for everyone/);
    fireEvent.change(input, { target: { value: "Study group" } });
    fireEvent.keyDown(input, { key: "Enter" });
    await waitFor(() => expect(groupView().nameChange?.state).toBe("sending"));
    const requestId = groupView().nameChange!.requestId;
    broadcast();
    await waitFor(() => expect(announcement()).toBe("Renaming group"));

    act(() => host.settleGroupNameChange(requestId, "done"));
    broadcast();
    await waitFor(() => expect(announcement()).toBe("Group renamed for everyone"));

    const recorded = recordAnnouncements();
    const loadCalls = vi.mocked(bridge.load_state).mock.calls.length;
    release();
    await waitForRequestSettled(loadCalls);
    recorded.stop();

    expect(recorded.texts).toEqual([]);
    expect(announcement()).toBe("Group renamed for everyone");
  });

  it.each([
    ["unnicknamed", undefined, "Group renamed for everyone"],
    ["nicknamed", "Crew", "Group renamed for everyone. You still see Crew."],
  ])("announces a %s rename once when the first snapshot already shows the new name", async (_label, nickname, done) => {
    const title = nickname ? "Crew" : "Weekend crew";
    seedGroup({}, nickname ? { nickname } : {});
    render(<App />);
    await waitFor(() => expect(headerTitle()).toBe(title));
    const input = await openEdit(title, /Rename for everyone/);
    // The rename completes before React renders a sending snapshot: the first snapshot after the request already shows the new name.
    vi.mocked(bridge.request_group_name_change).mockImplementation(async ({ conversationId, name }) => {
      host.groupOf(conversationId)!.name = name;
      return { accepted: true, requestId: "fast-rename" };
    });
    const recorded = recordAnnouncements();
    const loadCalls = vi.mocked(bridge.load_state).mock.calls.length;

    fireEvent.change(input, { target: { value: "Study group" } });
    fireEvent.keyDown(input, { key: "Enter" });
    await waitForRequestSettled(loadCalls);
    recorded.stop();

    expect(headerTitle()).toBe(nickname ?? "Study group");
    expect(recorded.texts.filter((text) => text === done)).toHaveLength(1);
    expect(announcement()).toBe(done);
  });

  it("announces a fast retry once when an undismissed failure is still on the group", async () => {
    seedGroup({ nameChange: { requestId: "old-fail", name: "Old attempt", state: "not_done", reason: "rejected" } });
    render(<App />);
    await waitFor(() => expect(headerTitle()).toBe("Weekend crew"));
    const input = await openEdit("Weekend crew", /Rename for everyone/);
    // The core completes the retry at once and keeps the older failure row, as its projection does.
    vi.mocked(bridge.request_group_name_change).mockImplementation(async ({ conversationId, name }) => {
      host.groupOf(conversationId)!.name = name;
      return { accepted: true, requestId: "fast-retry" };
    });
    const recorded = recordAnnouncements();
    const loadCalls = vi.mocked(bridge.load_state).mock.calls.length;

    fireEvent.change(input, { target: { value: "Fresh crew" } });
    fireEvent.keyDown(input, { key: "Enter" });
    await waitForRequestSettled(loadCalls);
    recorded.stop();

    expect(headerTitle()).toBe("Fresh crew");
    expect(groupView().nameChange?.requestId).toBe("old-fail");
    expect(recorded.texts.filter((text) => text === "Group renamed for everyone")).toHaveLength(1);
    expect(announcement()).toBe("Group renamed for everyone");
  });

  it("announces a retry once across an undismissed older failure: sending, then the new name with the old failure still shown", async () => {
    seedGroup({ nameChange: { requestId: "old-fail", name: "Old attempt", state: "not_done", reason: "rejected" } });
    render(<App />);
    await waitFor(() => expect(headerTitle()).toBe("Weekend crew"));
    const input = await openEdit("Weekend crew", /Rename for everyone/);
    // The core accepts the retry as in flight; the older failure row stays on the group until the retry settles.
    vi.mocked(bridge.request_group_name_change).mockImplementation(async ({ conversationId }) => {
      host.groupOf(conversationId)!.nameChange = { requestId: "retry-1", name: "Fresh crew", state: "sending" };
      return { accepted: true, requestId: "retry-1" };
    });
    const recorded = recordAnnouncements();
    const loadCalls = vi.mocked(bridge.load_state).mock.calls.length;

    fireEvent.change(input, { target: { value: "Fresh crew" } });
    fireEvent.keyDown(input, { key: "Enter" });
    await waitForRequestSettled(loadCalls);
    await waitFor(() => expect(announcement()).toBe("Renaming group"));

    // The retry lands: the group shows the new name and the older failure is still projected.
    groupView().name = "Fresh crew";
    groupView().nameChange = { requestId: "old-fail", name: "Old attempt", state: "not_done", reason: "rejected" };
    broadcast();
    await waitFor(() => expect(headerTitle()).toBe("Fresh crew"));
    await act(async () => { await new Promise((resolve) => setTimeout(resolve, 0)); });
    recorded.stop();

    expect(recorded.texts).toContain("Renaming group");
    expect(recorded.texts.filter((text) => text === "Group renamed for everyone")).toHaveLength(1);
    expect(announcement()).toBe("Group renamed for everyone");
    expect(alertText()).toBe("");
  });

  it("announces a fast completion once in open Group Details and leaves the sidebar announcer quiet", async () => {
    seedGroup();
    render(<App />);
    await waitFor(() => expect(headerTitle()).toBe("Weekend crew"));
    let release!: () => void;
    const gate = new Promise<void>((resolve) => { release = resolve; });
    // The core finishes the rename with no intermediate sending row: the name lands when the response is released, and no snapshot shows it earlier.
    vi.mocked(bridge.request_group_name_change).mockImplementation(async ({ conversationId, name }) => {
      await gate;
      host.groupOf(conversationId)!.name = name;
      return { accepted: true, requestId: "fast-rename" };
    });
    const input = await openEdit("Weekend crew", /Rename for everyone/);
    fireEvent.change(input, { target: { value: "Fresh crew" } });
    fireEvent.keyDown(input, { key: "Enter" });
    await waitFor(() => expect(bridge.request_group_name_change).toHaveBeenCalledWith({ conversationId: GROUP, name: "Fresh crew" }));

    const dialog = await openDetails();
    const status = dialog.querySelector("#group-name-change-status")!;
    const texts: string[] = [];
    const observer = new MutationObserver((records) => {
      for (const record of records) record.addedNodes.forEach((node) => { if (node.textContent) texts.push(node.textContent); });
    });
    observer.observe(status, { childList: true, subtree: true, characterData: true });
    const recorded = recordAnnouncements();
    const loadCalls = vi.mocked(bridge.load_state).mock.calls.length;

    release();
    await waitForRequestSettled(loadCalls);
    await waitFor(() => expect(status).toHaveTextContent("Group renamed for everyone"));
    await act(async () => { await new Promise((resolve) => setTimeout(resolve, 0)); });
    observer.disconnect();
    recorded.stop();

    expect(texts.filter((text) => text.includes("Group renamed for everyone"))).toHaveLength(1);
    expect(recorded.texts).toEqual([]);
    expect(announcement()).toBe("");
  });

  it("announces a refused rename while the dialog is closed and dismisses it from the details dialog", async () => {
    seedGroup();
    render(<App />);
    await waitFor(() => expect(headerTitle()).toBe("Weekend crew"));
    const input = await openEdit("Weekend crew", /Rename for everyone/);
    fireEvent.change(input, { target: { value: "Study group" } });
    fireEvent.keyDown(input, { key: "Enter" });
    await waitFor(() => expect(groupView().nameChange?.state).toBe("sending"));
    const requestId = groupView().nameChange!.requestId;

    act(() => host.settleGroupNameChange(requestId, { state: "not_done", reason: "rejected" }));
    broadcast();

    await waitFor(() => expect(alertText()).toContain("Couldn't rename the group"));
    const dialog = await openDetails();
    expect(dialog.querySelector('[data-name-change-state="not_done"]')).toBeInTheDocument();
    expect(dialog.querySelector("#group-name-change-detail")).toBeInTheDocument();

    fireEvent.click(document.getElementById("group-name-change-dismiss")!);

    await waitFor(() => expect(bridge.dismiss_group_name_change).toHaveBeenCalledWith(requestId));
    await waitFor(() => expect(groupView().nameChange).toBeUndefined());
  });

  it("announces an unknown outcome and shows it in the details dialog", async () => {
    seedGroup();
    render(<App />);
    await waitFor(() => expect(headerTitle()).toBe("Weekend crew"));
    const input = await openEdit("Weekend crew", /Rename for everyone/);
    fireEvent.change(input, { target: { value: "Study group" } });
    fireEvent.keyDown(input, { key: "Enter" });
    await waitFor(() => expect(groupView().nameChange?.state).toBe("sending"));

    act(() => host.settleGroupNameChange(groupView().nameChange!.requestId, "unknown"));
    broadcast();

    await waitFor(() => expect(alertText()).toContain("Not sure the group was renamed. Check on your phone."));
    const dialog = await openDetails();
    expect(dialog.querySelector('[data-name-change-state="unknown"]')).toBeInTheDocument();
  });
});

describe("guards", () => {
  it("clears nickname announcements when the vault locks", async () => {
    seedGroup({}, { nickname: "Crew" });
    render(<App />);
    const input = await openEdit("Crew", /Rename for everyone/);
    fireEvent.change(input, { target: { value: "Study group" } });
    fireEvent.keyDown(input, { key: "Enter" });
    await waitFor(() => expect(groupView().nameChange?.state).toBe("sending"));
    act(() => host.settleGroupNameChange(groupView().nameChange!.requestId, "done"));
    broadcast();
    await waitFor(() => expect(announcement()).toBe("Group renamed for everyone. You still see Crew."));
    host.encryption = { state: "locked" } as DesktopSnapshot["encryption"];
    broadcast();
    await waitFor(() => expect(announcement()).toBe(""));
    expect(document.getElementById("conversation-rename-announcer")).not.toHaveTextContent("Crew");
  });

  it("rechecks availability before submitting an existing everyone draft", async () => {
    seedGroup();
    render(<App />);
    const input = await openEdit("Weekend crew", /Rename for everyone/);
    fireEvent.change(input, { target: { value: "Study group" } });
    Object.assign(groupView(), { canChangeName: false, nameChangeUnavailableReason: "offline" });
    broadcast();
    await waitFor(async () => {
      const snapshot = await bridge.load_state();
      expect(snapshot.conversations.find((conversation) => conversation.id === GROUP)?.group?.nameChangeUnavailableReason).toBe("offline");
    });
    fireEvent.keyDown(input, { key: "Enter" });
    await waitFor(() => expect(renameInput()).toHaveAttribute("aria-invalid", "true"));
    expect(renameInput()).toHaveValue("Study group");
    expect(inlineRenameAlert()).toHaveTextContent(groupNameChangeUnavailableText("offline")!);
    expect(alertText()).toBe("");
    expect(bridge.request_group_name_change).not.toHaveBeenCalled();
  });

  it("guards an in-flight group rename across reopened dialogs", async () => {
    seedGroup();
    vi.mocked(bridge.request_group_name_change).mockReturnValue(new Promise(() => {}));
    render(<App />);
    await openDetails();
    fireEvent.click(document.getElementById("group-details-rename-trigger")!);
    fireEvent.change(document.getElementById("group-details-rename-input")!, { target: { value: "Study group" } });
    fireEvent.click(document.getElementById("group-details-rename-save")!);
    await waitFor(() => expect(bridge.request_group_name_change).toHaveBeenCalledTimes(1));
    fireEvent.keyDown(document, { key: "Escape" });
    await waitFor(() => expect(document.getElementById("group-details-dialog")).not.toBeInTheDocument());
    await openDetails();
    const trigger = document.getElementById("group-details-rename-trigger")!;
    fireEvent.click(trigger);
    const input = document.getElementById("group-details-rename-input");
    if (input) {
      fireEvent.change(input, { target: { value: "Another group" } });
      fireEvent.click(document.getElementById("group-details-rename-save")!);
    } else {
      expect(trigger).toHaveAttribute("aria-disabled", "true");
    }
    expect(bridge.request_group_name_change).toHaveBeenCalledTimes(1);
  });

  it("keeps the in-flight guard until the follow-up refresh settles", async () => {
    seedGroup();
    render(<App />);
    await waitFor(() => expect(headerTitle()).toBe("Weekend crew"));
    await openDetails();
    fireEvent.click(document.getElementById("group-details-rename-trigger")!);
    fireEvent.change(document.getElementById("group-details-rename-input")!, { target: { value: "Study group" } });
    vi.mocked(bridge.load_state).mockImplementation(() => new Promise(() => {}));
    fireEvent.click(document.getElementById("group-details-rename-save")!);
    await waitFor(() => expect(bridge.request_group_name_change).toHaveBeenCalledTimes(1));
    await waitFor(() => expect(document.querySelector('[data-conversation-pending="rename"]')).not.toBeInTheDocument());

    fireEvent.keyDown(document, { key: "Escape" });
    await waitFor(() => expect(document.getElementById("group-details-dialog")).not.toBeInTheDocument());
    await openDetails();
    fireEvent.click(document.getElementById("group-details-rename-trigger")!);
    const input = document.getElementById("group-details-rename-input");
    if (input) {
      fireEvent.change(input, { target: { value: "Another group" } });
      fireEvent.click(document.getElementById("group-details-rename-save")!);
    }
    await act(async () => {});
    expect(bridge.request_group_name_change).toHaveBeenCalledTimes(1);
  });

  it("announces a pending dialog rename only inside the dialog", async () => {
    seedGroup();
    render(<App />);
    await openDetails();
    fireEvent.click(document.getElementById("group-details-rename-trigger")!);
    fireEvent.change(document.getElementById("group-details-rename-input")!, { target: { value: "Study group" } });
    fireEvent.click(document.getElementById("group-details-rename-save")!);
    await waitFor(() => expect(document.getElementById("group-name-change-status")).toHaveTextContent("Renaming group"));
    expect(announcement()).toBe("");
  });

  it("keeps the dialog clear nickname action disabled while writes are paused", async () => {
    seedGroup({}, { nickname: "Crew" });
    patchSnapshot({ writesPaused: true });
    render(<App />);
    await openDetails();
    const button = document.getElementById("group-details-use-original-name")!;
    expect(button).toHaveAttribute("aria-disabled", "true");
    fireEvent.click(button);
    expect(bridge.set_conversation_nickname).not.toHaveBeenCalled();
  });

  it.each(["me", "everyone"])("cancels %s editing on a same-row outside click without changing selection", async (mode) => {
    seedGroup();
    render(<App />);
    const input = await openEdit("Weekend crew", mode === "me" ? "Rename for me" : /Rename for everyone/);
    fireEvent.change(input, { target: { value: "Draft" } });
    const row = await rowFor("Weekend crew");
    fireEvent.pointerDown(row.querySelector("[data-avatar-color]")!);
    await waitFor(() => expect(renameInput()).toBeNull());
    expect(headerTitle()).toBe("Weekend crew");
    expect(bridge.set_conversation_nickname).not.toHaveBeenCalled();
    expect(bridge.request_group_name_change).not.toHaveBeenCalled();
  });

  it("does not save a normalized unchanged original name", async () => {
    seedDirect({ name: "Alex  Rivera" });
    render(<App />);
    const input = await openEdit("Alex  Rivera", "Rename for me");
    fireEvent.keyDown(input, { key: "Enter" });
    await waitFor(() => expect(renameInput()).toBeNull());
    expect(bridge.set_conversation_nickname).not.toHaveBeenCalled();
  });

  it("shows original-name tooltips and spaced group participant text", async () => {
    seedDirect({ nickname: "Bestie" });
    seedGroup({}, { nickname: "Crew" });
    render(<App />);
    await waitFor(() => expect(headerTitle()).toBe("Crew"));
    const original = document.querySelector("[data-conversation-original-name]");
    expect(original).toHaveAttribute("title", "Weekend crew");
    expect(document.querySelector("[data-conversation-participants]")?.textContent).toMatch(/Weekend crew\s+3 people/);
    expect(document.querySelector("[data-conversation-participants]")?.textContent).not.toMatch(/[·•|—]/);
    fireEvent.click((await rowFor("Bestie")).querySelector("button")!);
    await waitFor(() => expect(headerTitle()).toBe("Bestie"));
    expect(document.querySelector("[data-conversation-original-name]")).toHaveAttribute("title", "Alex Rivera");
  });

  it("shows the nickname on a message search hit titled with the original name", async () => {
    seedDirect({ nickname: "Bestie" });
    vi.spyOn(bridge, "search_local").mockImplementation(async ({ query }) => ({
      query, items: [{ kind: "message", conversationId: DIRECT, messageId: "message-direct-1", title: "Alex Rivera", snippet: "Hi there", timestamp: "1000" }],
      indexState: "ready", hasMore: { conversation: false, message: false, contact: false },
    }));
    render(<App />);
    await waitFor(() => expect(headerTitle()).toBe("Bestie"));
    fireEvent.change(screen.getByRole("combobox", { name: "Search Peppy" }), { target: { value: "Hi" } });
    await waitFor(() => expect(document.querySelector("[data-search-hit]")).toHaveTextContent("Bestie"));
    expect(document.querySelector("[data-search-hit]")).not.toHaveTextContent("Alex Rivera");
  });

  it("clears an open rename when the app locks", async () => {
    seedDirect();
    render(<App />);
    await waitFor(() => expect(headerTitle()).toBe("Alex Rivera"));
    await openEdit("Alex Rivera", "Rename for me");

    host.encryption = { state: "locked" } as DesktopSnapshot["encryption"];
    broadcast();

    await waitFor(() => expect(renameInput()).toBeNull());
  });

  it("does not open a rename while writes are paused", async () => {
    seedGroup();
    patchSnapshot({ writesPaused: true });
    render(<App />);
    await waitFor(() => expect(headerTitle()).toBe("Weekend crew"));

    const menu = await openRowMenu("Weekend crew");
    fireEvent.click(within(menu).getByRole("menuitem", { name: "Rename for me" }));

    expect(renameInput()).toBeNull();
    expect(bridge.set_conversation_nickname).not.toHaveBeenCalled();
  });
});
