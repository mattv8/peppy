import "@testing-library/jest-dom/vitest";
import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { ConversationView, GroupView, SendResultView } from "@peppy/desktop-ui/bridge-contracts";
import { formatPhoneNumber, UPDATE_PAUSED_DESCRIPTION } from "@peppy/desktop-ui";
import { App } from "./App";
import { bridge } from "./bridge/bridge";
import { peppyCopy } from "./generated/peppyCopy";
import { cleanupAppTest, resetAppStorage } from "./test-support/appSetup";
import { createHost, installAppHost, MMS_SIM, SMS_ONLY } from "./test-support/appHost";
import { conversationWireDefaults } from "./test-support/conversationWireDefaults";

type Host = ReturnType<typeof createHost>;

const GROUP = "conv-capable";
const SECOND = "conv-second-crew";
// 555 is not a number the phone-number input accepts; these use the 202 area code the rail tests use.
const ALEX = "+12025550142";
const SAM = "+12025550199";
const NEW = "+12025550177";
const OTHER = "+12025550123";
const THIRD = "+12025550188";
const GATEWAY = "gw-phone";

let host: Host;
let listeners: Parameters<typeof installAppHost>[1];

/** Re-reads the host's snapshot, as the native hint does. */
const broadcast = () => act(() => {
  for (const listener of [...listeners.hintListeners]) listener();
});

/** Seeds a live group the user can change, with its draft on the MMS gateway. */
function seedGroup(group: Partial<GroupView> = {}) {
  host.conversations.unshift({
    ...conversationWireDefaults,
    id: GROUP,
    name: "Weekend crew",
    preview: "Saturday works",
    unread: 0,
    participants: [ALEX, SAM, OTHER],
    messages: [{ id: "message-group-1", revision: "1", sender: "other", senderAddress: ALEX, body: "Plans for Saturday?", timestamp: "1000", transport: "rcs", attachments: [] }],
    group: { name: "Weekend crew", members: [ALEX, SAM, OTHER], state: "live", memberRevision: "3", canCreate: false, createNeedsConfirmation: false, canChangeMembers: true, canChangeName: false, memberChanges: [], memberChangeSettling: false, notices: [], ...group },
  } as ConversationView);
  host.drafts.set(GROUP, { id: `draft-${GROUP}`, conversationId: GROUP, text: "", recipientIds: [], attachmentIds: [], gatewayId: GATEWAY, simId: "sim-2", revision: "1" } as Parameters<Host["drafts"]["set"]>[1]);
}

const groupView = () => host.groupOf(GROUP)!;

/** The header's add-people button, once it has rendered. */
async function headerAddButton() {
  return waitFor(() => {
    const found = document.getElementById("header-add-people");
    expect(found).toBeInTheDocument();
    return found!;
  });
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

const addInput = () => document.getElementById("group-member-add-input") as HTMLInputElement;
const addForm = () => document.getElementById("group-member-add") as HTMLFormElement;
const submitButton = () => document.getElementById("group-member-add-submit") as HTMLButtonElement;
/** A roster row by its member address (ids cannot hold the "+" of a number in a CSS selector). */
const rowOf = (member: string) => document.querySelector<HTMLElement>(`[data-member-address="${member}"]`);
const removeButton = (member: string) => document.querySelector<HTMLButtonElement>(`[data-member-remove="${member}"]`)!;
const noteText = () => document.getElementById("group-member-change-note")?.textContent ?? "";

/** Types a number into the add field and commits it with Enter. */
function commitAddress(address: string) {
  fireEvent.change(addInput(), { target: { value: address } });
  fireEvent.keyDown(addInput(), { key: "Enter" });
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

describe("dialog on a capable group", () => {
  it("renders the add form and remove buttons only when the group can change members", async () => {
    seedGroup();
    const { unmount } = render(<App />);
    const dialog = await openDetails();
    expect(dialog.querySelector("#group-member-add")).toBeInTheDocument();
    expect(dialog.querySelectorAll("[data-member-remove]")).toHaveLength(3);
    unmount();

    host = createHost();
    host.gateways = [MMS_SIM];
    installAppHost(host, listeners);
    seedGroup({ canChangeMembers: false });
    render(<App />);
    const plain = await openDetails();
    expect(plain.querySelector("#group-member-add")).toBeNull();
    expect(plain.querySelectorAll("[data-member-remove]")).toHaveLength(0);
  });

  it("counts the roster plus you in the heading and leaves pending adds out of it", async () => {
    seedGroup();
    host.requestGroupMemberChange({ conversationId: GROUP, action: "add", member: NEW });
    render(<App />);
    await openDetails();
    expect(document.getElementById("group-members-heading")).toHaveTextContent(/Members\s*4$/);
    expect(document.getElementById(`group-member-pending-${NEW}`)).toBeInTheDocument();
  });

  it("lists you first, with no remove control", async () => {
    seedGroup();
    render(<App />);
    await openDetails();
    const self = document.getElementById("group-member-self")!;
    expect(document.getElementById("group-members-list")!.firstElementChild).toBe(self);
    expect(self.querySelector("[data-member-remove]")).toBeNull();
  });

  it("commits an address on Enter, and submits a single chip on Enter with an empty field", async () => {
    seedGroup();
    render(<App />);
    await openDetails();
    commitAddress(NEW);
    expect(document.querySelector(`#group-member-add-chip [data-recipient-id="${NEW}"]`)).toBeInTheDocument();
    expect(bridge.request_group_member_change).not.toHaveBeenCalled();
    fireEvent.keyDown(addForm(), { key: "Enter" });
    await waitFor(() => expect(bridge.request_group_member_change).toHaveBeenCalledTimes(1));
    expect(bridge.request_group_member_change).toHaveBeenCalledWith({ conversationId: GROUP, action: "add", member: NEW });
  });

  it("commits nothing for a two-number paste and says to add one at a time", async () => {
    seedGroup();
    render(<App />);
    await openDetails();
    fireEvent.paste(addInput(), { clipboardData: { getData: () => `${NEW}, ${SAM}` } });
    expect(document.getElementById("group-member-add-error")).toHaveTextContent(peppyCopy.group_member_add_one_at_a_time);
    expect(document.querySelectorAll("#group-member-add-chip [data-recipient-id]")).toHaveLength(0);
    expect(bridge.request_group_member_change).not.toHaveBeenCalled();
  });

  it("shows that a roster member is already in the group and makes no bridge call", async () => {
    seedGroup();
    render(<App />);
    await openDetails();
    commitAddress(ALEX);
    expect(document.getElementById("group-member-add-error")).toHaveTextContent(fillName(peppyCopy.group_member_add_already, ALEX));
    expect(bridge.request_group_member_change).not.toHaveBeenCalled();
  });

  it("confirms a removal inline, with focus on Cancel, Escape closes only the confirmation, and Confirm sends the removal", async () => {
    seedGroup();
    const dialog = await openDetailsAfterRender();
    fireEvent.click(removeButton(SAM));
    const confirmation = document.getElementById("group-member-remove-confirmation")!;
    expect(confirmation).toBeInTheDocument();
    expect(document.activeElement).toBe(document.getElementById("group-member-remove-cancel"));
    fireEvent.keyDown(document.getElementById("group-member-remove-cancel")!, { key: "Escape" });
    expect(document.getElementById("group-member-remove-confirmation")).toBeNull();
    expect(dialog).toBeInTheDocument();
    expect(document.getElementById("group-details-dialog")).toBeInTheDocument();
    expect(document.activeElement).toBe(removeButton(SAM));

    fireEvent.click(removeButton(SAM));
    fireEvent.click(document.getElementById("group-member-remove-confirm")!);
    await waitFor(() => expect(bridge.request_group_member_change).toHaveBeenCalledWith({ conversationId: GROUP, action: "remove", member: SAM }));
  });

  it("disables submit and remove, makes no call, and explains the wait while a change is sending", async () => {
    seedGroup();
    host.requestGroupMemberChange({ conversationId: GROUP, action: "add", member: NEW });
    render(<App />);
    await openDetails();
    expect(removeButton(SAM)).toHaveAttribute("aria-disabled", "true");
    fireEvent.change(addInput(), { target: { value: OTHER } });
    fireEvent.keyDown(addInput(), { key: "Enter" });
    expect(submitButton()).toHaveAttribute("aria-disabled", "true");
    fireEvent.click(submitButton());
    fireEvent.click(removeButton(ALEX));
    expect(bridge.request_group_member_change).not.toHaveBeenCalled();
    expect(document.getElementById("group-member-remove-confirmation")).toBeNull();
    expect(noteText()).toBe(peppyCopy.group_member_change_wait);
  });

  it("shows a sending add as a pending row after you, and moves it to the roster when the roster gains the member", async () => {
    seedGroup();
    const { requestId } = host.requestGroupMemberChange({ conversationId: GROUP, action: "add", member: NEW }) as { requestId: string };
    render(<App />);
    await openDetails();
    const pending = document.getElementById(`group-member-pending-${NEW}`)!;
    expect(document.getElementById("group-member-self")!.nextElementSibling).toBe(pending);
    expect(pending).toHaveAttribute("aria-busy", "true");
    host.settleGroupMemberChange(requestId, "done");
    host.setGroupRoster(GROUP, [ALEX, SAM, NEW], "4");
    broadcast();
    await waitFor(() => expect(document.getElementById(`group-member-pending-${NEW}`)).toBeNull());
    expect(document.getElementById(`group-member-${NEW}`)).toBeInTheDocument();
  });

  it("shows Updating until the roster matches once a sending entry has gone", async () => {
    seedGroup();
    const { requestId } = host.requestGroupMemberChange({ conversationId: GROUP, action: "add", member: NEW }) as { requestId: string };
    render(<App />);
    await openDetails();
    host.settleGroupMemberChange(requestId, "done");
    broadcast();
    await waitFor(() => expect(document.getElementById(`group-member-pending-${NEW}`)).toHaveAttribute("data-member-change-state", "settling"));
    expect(document.getElementById(`group-member-pending-${NEW}`)).toHaveTextContent(peppyCopy.group_member_change_settling);
    host.setGroupRoster(GROUP, [ALEX, SAM, NEW], "4");
    broadcast();
    await waitFor(() => expect(document.getElementById(`group-member-pending-${NEW}`)).toBeNull());
  });

  it.each([
    ["expired", "group_member_change_reason_expired"],
    ["members_changed", "group_member_change_reason_members_changed"],
    ["not_member", "group_member_change_reason_not_member"],
    ["group_unavailable", "group_member_change_reason_group_unavailable"],
    ["link_unavailable", "group_member_change_reason_link_unavailable"],
    ["rejected", "group_member_change_reason_rejected"],
    ["busy", "group_member_change_reason_busy"],
  ] as const)("shows the exact copy for a not_done %s reason", async (reason, key) => {
    seedGroup();
    const { requestId } = host.requestGroupMemberChange({ conversationId: GROUP, action: "remove", member: SAM }) as { requestId: string };
    render(<App />);
    await openDetails();
    host.settleGroupMemberChange(requestId, { state: "not_done", reason });
    broadcast();
    const detail = await waitFor(() => {
      const found = document.getElementById(`group-member-change-detail-${SAM}`);
      expect(found).toHaveTextContent(fillName(peppyCopy[key], SAM));
      return found!;
    });
    expect(detail.textContent).toBe(fillName(peppyCopy[key], SAM));
    expect(rowOf(SAM)?.querySelector("[data-member-change-state]")).toHaveAttribute("data-member-change-state", "not_done");
  });

  it("shows an unknown change with the dotted badge and no retry, and dismisses it with focus on the row's remove button", async () => {
    seedGroup();
    const { requestId } = host.requestGroupMemberChange({ conversationId: GROUP, action: "remove", member: SAM }) as { requestId: string };
    render(<App />);
    await openDetails();
    host.settleGroupMemberChange(requestId, "unknown");
    broadcast();
    await waitFor(() => expect(document.getElementById(`group-member-change-detail-${SAM}`)).toHaveTextContent(fillName(peppyCopy.group_member_change_unknown_detail_remove, SAM)));
    expect(rowOf(SAM)?.querySelector('[data-member-change-state="unknown"]')).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: /retry/i })).toBeNull();
    fireEvent.click(document.querySelector<HTMLButtonElement>(`[data-member-change-dismiss="${requestId}"]`)!);
    expect(bridge.dismiss_group_member_change).toHaveBeenCalledWith(requestId);
    await waitFor(() => expect(document.getElementById(`group-member-change-detail-${SAM}`)).toBeNull());
    expect(document.activeElement).toBe(removeButton(SAM));
  });

  it("announces a refusal assertively and a sending change politely, once per state, and nothing on reopen", async () => {
    seedGroup();
    const { requestId } = host.requestGroupMemberChange({ conversationId: GROUP, action: "add", member: NEW }) as { requestId: string };
    render(<App />);
    const dialog = await openDetails();
    const status = document.getElementById("group-member-change-status")!;
    const alert = document.getElementById("group-member-change-alert")!;
    expect(dialog.contains(status) && dialog.contains(alert)).toBe(true);
    expect(status).toHaveAttribute("role", "status");
    expect(alert).toHaveAttribute("role", "alert");
    expect(status).toHaveTextContent("");
    host.settleGroupMemberChange(requestId, { state: "not_done", reason: "busy" });
    broadcast();
    await waitFor(() => expect(alert).toHaveTextContent(`${peppyCopy.group_member_change_not_added}. ${peppyCopy.group_member_change_reason_busy}`));
    fireEvent.click(document.getElementById("group-details-close")!);
    await openDetails();
    expect(document.getElementById("group-member-change-alert")).toHaveTextContent("");
    expect(document.getElementById("group-member-change-status")).toHaveTextContent("");
  });

  it("disables the controls described by the paused copy while writes are paused", async () => {
    seedGroup();
    const load = host.load;
    host.load = (id?: string) => ({ ...load(id), writesPaused: true });
    render(<App />);
    await openDetails();
    fireEvent.change(addInput(), { target: { value: NEW } });
    fireEvent.keyDown(addInput(), { key: "Enter" });
    expect(submitButton()).toHaveAttribute("aria-disabled", "true");
    // The paused sentence is the note's text; the control is described by the note once, not by a second copy.
    expect(submitButton().getAttribute("aria-describedby")).toBe("group-member-change-note");
    expect(noteText()).toBe(UPDATE_PAUSED_DESCRIPTION);
    fireEvent.click(submitButton());
    expect(bridge.request_group_member_change).not.toHaveBeenCalled();
    expect(removeButton(SAM)).toHaveAttribute("aria-disabled", "true");
  });

  it("shows the link note and disables the controls when the phone link is known to be unhealthy", async () => {
    seedGroup();
    const load = host.load;
    host.load = (id?: string) => ({ ...load(id), rcsStatus: { gateways: [{ gatewayId: GATEWAY, state: "linked", current: true, available: false, healthy: false, phoneResponsive: false, observedAtMs: "0", capabilityRevision: "1", expiresAtMs: String(Date.now() + 60_000) }], eligibilities: [] } } as ReturnType<Host["load"]>);
    render(<App />);
    await openDetails();
    expect(noteText()).toBe(peppyCopy.group_member_change_link_note);
    expect(removeButton(SAM)).toHaveAttribute("aria-disabled", "true");
    expect(submitButton()).toHaveAttribute("aria-disabled", "true");
  });

  it("disables add at twenty other people with the full note, and removal at two with the minimum note", async () => {
    const twenty = Array.from({ length: 20 }, (_, index) => `+1202555${String(1000 + index)}`);
    seedGroup({ members: twenty, memberRevision: "9" });
    render(<App />);
    await openDetails();
    fireEvent.change(addInput(), { target: { value: NEW } });
    fireEvent.keyDown(addInput(), { key: "Enter" });
    expect(submitButton()).toHaveAttribute("aria-disabled", "true");
    expect(noteText()).toBe(peppyCopy.group_member_add_full_note);
  });

  it("disables removal, with its note, when only two other people remain", async () => {
    seedGroup({ members: [ALEX, SAM] });
    render(<App />);
    await openDetails();
    expect(removeButton(SAM)).toHaveAttribute("aria-disabled", "true");
    expect(noteText()).toBe(peppyCopy.group_member_remove_min_note);
  });
});

describe("header button on a capable group", () => {
  it("is a menu button whose expanded state follows the menu", async () => {
    seedGroup();
    render(<App />);
    const button = await waitFor(() => {
      const found = document.getElementById("header-add-people");
      expect(found).toBeInTheDocument();
      return found!;
    });
    expect(button).toHaveAttribute("aria-haspopup", "menu");
    expect(button).toHaveAttribute("aria-expanded", "false");
    fireEvent.click(button);
    expect(button).toHaveAttribute("aria-expanded", "true");
    expect(document.getElementById("header-add-people-menu")).toBeInTheDocument();
  });

  it("opens on the first item with ArrowDown and the last with ArrowUp, and closes on Escape with focus on the button", async () => {
    seedGroup();
    render(<App />);
    const button = await headerAddButton();
    fireEvent.keyDown(button, { key: "ArrowDown" });
    expect(document.activeElement).toBe(document.querySelector('[data-add-people-action="this-group"]'));
    fireEvent.keyDown(document.activeElement!, { key: "Escape" });
    expect(document.getElementById("header-add-people-menu")).toBeNull();
    expect(document.activeElement).toBe(button);
    fireEvent.keyDown(button, { key: "ArrowUp" });
    expect(document.activeElement).toBe(document.querySelector('[data-add-people-action="new-group"]'));
  });

  it("closes on Tab and on an outside press", async () => {
    seedGroup();
    render(<App />);
    const button = await headerAddButton();
    fireEvent.click(button);
    fireEvent.keyDown(document.activeElement!, { key: "Tab" });
    expect(document.getElementById("header-add-people-menu")).toBeNull();
    fireEvent.click(button);
    fireEvent.pointerDown(document.body);
    expect(document.getElementById("header-add-people-menu")).toBeNull();
  });

  it("'Add to this group' opens the dialog on the add field, and closing it focuses the header button", async () => {
    seedGroup();
    render(<App />);
    const button = await headerAddButton();
    fireEvent.click(button);
    fireEvent.click(document.querySelector('[data-add-people-action="this-group"]')!);
    await waitFor(() => expect(document.getElementById("group-details-dialog")).toBeInTheDocument());
    expect(document.activeElement).toBe(addInput());
    fireEvent.click(document.getElementById("group-details-close")!);
    expect(document.activeElement).toBe(document.getElementById("header-add-people"));
  });

  it("keeps a direct toggle with no menu role on a group that cannot change members", async () => {
    seedGroup({ canChangeMembers: false });
    render(<App />);
    const button = await headerAddButton();
    expect(button).not.toHaveAttribute("aria-haspopup");
    expect(button).toHaveAttribute("aria-expanded", "false");
    fireEvent.click(button);
    await waitFor(() => expect(document.getElementById("draft-recipients")).toBeInTheDocument());
    expect(document.getElementById("header-add-people-menu")).toBeNull();
  });

  it("'Start a new group' starts the add-people session, which then drops the menu role and a click closes it", async () => {
    seedGroup();
    render(<App />);
    const button = await headerAddButton();
    fireEvent.click(button);
    fireEvent.click(document.querySelector('[data-add-people-action="new-group"]')!);
    await waitFor(() => expect(document.getElementById("draft-recipients")).toBeInTheDocument());
    const session = document.getElementById("header-add-people")!;
    expect(session).not.toHaveAttribute("aria-haspopup");
    expect(session).toHaveAttribute("aria-expanded", "true");
    expect(session).toHaveAttribute("aria-controls", "draft-recipients");
    fireEvent.click(session);
    expect(document.getElementById("header-add-people-menu")).toBeNull();
    await waitFor(() => expect(document.getElementById("draft-recipients")).toBeNull());
  });
});

describe("composer while a change is unsettled", () => {
  it("disables Send, does not send on Enter, keeps typing, and re-enables Send when the request settles", async () => {
    seedGroup();
    const { requestId } = host.requestGroupMemberChange({ conversationId: GROUP, action: "add", member: NEW }) as { requestId: string };
    render(<App />);
    const textarea = await screen.findByRole<HTMLTextAreaElement>("textbox", { name: "Message" });
    fireEvent.change(textarea, { target: { value: "Saturday works" } });
    expect(textarea).toHaveValue("Saturday works");
    expect(document.getElementById("composer-group-member-sending")).toHaveTextContent(peppyCopy.composer_status_member_change_sending);
    expect(screen.getByRole("button", { name: "Send" })).toBeDisabled();
    fireEvent.keyDown(textarea, { key: "Enter" });
    expect(bridge.send_draft).not.toHaveBeenCalled();
    host.settleGroupMemberChange(requestId, "done");
    host.setGroupRoster(GROUP, [ALEX, SAM, NEW], "4");
    broadcast();
    await waitFor(() => expect(screen.getByRole("button", { name: "Send" })).toBeEnabled());
  });

  it("reports a refused change in the composer with a review action in the main window", async () => {
    seedGroup();
    const { requestId } = host.requestGroupMemberChange({ conversationId: GROUP, action: "add", member: NEW }) as { requestId: string };
    host.settleGroupMemberChange(requestId, { state: "not_done", reason: "rejected" });
    render(<App />);
    await waitFor(() => expect(document.getElementById("composer-group-member-change")).toHaveAttribute("role", "alert"));
    expect(screen.getByRole("button", { name: peppyCopy.group_member_change_review_label })).toBeInTheDocument();
  });
});

/** Makes the group's dialog open after the host state is seeded: the test's own render is the first. */
async function openDetailsAfterRender() {
  render(<App />);
  return openDetails();
}

/** The copy template with its {name} filled, as the dialog fills it. */
function fillName(template: string, address: string) {
  return template.replace("{name}", formatPhoneNumber(address));
}

describe("fix round 1: send hold", () => {
  it("holds 'Send to updated group' while a change is unsettled, and sends once it settles", async () => {
    seedGroup();
    render(<App />);
    const textarea = await screen.findByRole<HTMLTextAreaElement>("textbox", { name: "Message" });
    fireEvent.change(textarea, { target: { value: "Keep me" } });
    const refusal: SendResultView = { accepted: false, status: "failed-before-submit", reason: "members_changed", group: { members: [ALEX, SAM, OTHER, NEW], memberRevision: "4" } };
    vi.mocked(bridge.send_draft).mockResolvedValueOnce(refusal);
    fireEvent.click(await waitFor(() => {
      const send = screen.getByRole("button", { name: "Send" });
      expect(send).toBeEnabled();
      return send;
    }));
    const alert = await waitFor(() => {
      const found = document.getElementById("composer-group-changed");
      expect(found).toHaveAttribute("role", "alert");
      return found!;
    });
    fireEvent.click(alert.querySelector<HTMLButtonElement>("[data-inline-status-trigger]")!);
    const resend = await waitFor(() => {
      const found = document.getElementById("group-send-updated");
      expect(found).toBeInTheDocument();
      return found!;
    });

    const request = host.requestGroupMemberChange({ conversationId: GROUP, action: "add", member: NEW }) as { requestId: string };
    broadcast();
    await waitFor(() => expect(document.getElementById("group-send-updated")).toHaveAttribute("aria-disabled", "true"));
    expect(document.getElementById("group-send-updated")).toHaveAttribute("aria-describedby", "composer-group-member-sending");
    expect(document.getElementById("group-send-updated")).toHaveAttribute("title", peppyCopy.composer_status_member_change_sending);
    fireEvent.click(resend);
    expect(bridge.send_draft).toHaveBeenCalledTimes(1);

    host.settleGroupMemberChange(request.requestId, "done");
    host.setGroupRoster(GROUP, [ALEX, SAM, OTHER, NEW], "4");
    broadcast();
    await waitFor(() => expect(document.getElementById("group-send-updated")).not.toHaveAttribute("aria-disabled"));
    fireEvent.click(document.getElementById("group-send-updated")!);
    await waitFor(() => expect(bridge.send_draft).toHaveBeenCalledTimes(2));
  });
});

describe("fix round 1b: Create again during the hold", () => {
  it("gives 'Create again' the hold reason as its title while a change is unsettled", async () => {
    seedGroup();
    render(<App />);
    const textarea = await screen.findByRole<HTMLTextAreaElement>("textbox", { name: "Message" });
    fireEvent.change(textarea, { target: { value: "Saturday works" } });
    vi.mocked(bridge.send_draft).mockResolvedValueOnce({ accepted: false, status: "failed-before-submit", reason: "create_unconfirmed" } as SendResultView);
    fireEvent.click(await waitFor(() => {
      const send = screen.getByRole("button", { name: "Send" });
      expect(send).toBeEnabled();
      return send;
    }));
    const alert = await waitFor(() => {
      const found = document.getElementById("composer-group-create-unconfirmed");
      expect(found).toBeInTheDocument();
      return found!;
    });
    fireEvent.click(alert.querySelector<HTMLButtonElement>("[data-inline-status-trigger]")!);
    await waitFor(() => expect(document.getElementById("group-create-again")).toBeInTheDocument());
    host.requestGroupMemberChange({ conversationId: GROUP, action: "add", member: NEW });
    broadcast();
    await waitFor(() => expect(document.getElementById("group-create-again")).toHaveAttribute("aria-disabled", "true"));
    expect(document.getElementById("group-create-again")).toHaveAttribute("title", peppyCopy.composer_status_member_change_sending);
  });
});

describe("fix round 1b: owner link health", () => {
  /** Two phones on the account: the snapshot lists both, and the rcs status gives each one's link. */
  function useGateways(gateways: Array<{ id: string; healthy: boolean }>) {
    host.gateways = gateways.map((gateway, index) => ({ ...(index === 0 ? MMS_SIM : SMS_ONLY), id: gateway.id, simId: `sim-${index + 1}` }));
    const load = host.load;
    host.load = (id?: string) => ({
      ...load(id),
      rcsStatus: {
        gateways: gateways.map((gateway) => ({ gatewayId: gateway.id, state: "linked", current: true, available: true, healthy: gateway.healthy, phoneResponsive: gateway.healthy, observedAtMs: "0", capabilityRevision: "1", expiresAtMs: String(Date.now() + 60_000) })),
        eligibilities: [],
      },
    } as ReturnType<Host["load"]>);
  }

  it("with two phones and the draft's phone unhealthy, shows no note and leaves the controls enabled", async () => {
    seedGroup();
    useGateways([{ id: GATEWAY, healthy: false }, { id: "gw-second", healthy: true }]);
    render(<App />);
    await openDetails();
    expect(document.getElementById("group-member-change-note")).toBeNull();
    expect(submitButton()).not.toHaveAttribute("aria-disabled");
    expect(removeButton(SAM)).not.toHaveAttribute("aria-disabled");
  });

  it("with two phones, a request the owner never answers ends as not done with the expired copy", async () => {
    seedGroup();
    useGateways([{ id: GATEWAY, healthy: true }, { id: "gw-second", healthy: false }]);
    render(<App />);
    await openDetails();
    const { requestId } = host.requestGroupMemberChange({ conversationId: GROUP, action: "remove", member: SAM }) as { requestId: string };
    host.settleGroupMemberChange(requestId, { state: "not_done", reason: "expired" });
    broadcast();
    await waitFor(() => expect(document.getElementById(`group-member-change-detail-${SAM}`)).toHaveTextContent(peppyCopy.group_member_change_reason_expired));
  });

  it("with one phone that is unhealthy, shows the link note and disables the controls", async () => {
    seedGroup();
    useGateways([{ id: GATEWAY, healthy: false }]);
    render(<App />);
    await openDetails();
    expect(document.getElementById("group-member-change-note")).toHaveTextContent(peppyCopy.group_member_change_link_note);
    expect(submitButton()).toHaveAttribute("aria-disabled", "true");
    expect(removeButton(SAM)).toHaveAttribute("aria-disabled", "true");
  });
});

/** A second live group with the same members, for the switch between groups. */
function seedSecondGroup() {
  host.conversations.push({
    ...conversationWireDefaults,
    id: SECOND,
    name: "Second crew",
    preview: "",
    unread: 0,
    participants: [ALEX, SAM, OTHER],
    messages: [],
    group: { name: "Second crew", members: [ALEX, SAM, OTHER], state: "live", memberRevision: "1", canCreate: false, createNeedsConfirmation: false, canChangeMembers: true, canChangeName: false, memberChanges: [], memberChangeSettling: false, notices: [] },
  } as ConversationView);
}

describe("final fix C: send and navigation", () => {
  /** Holds the next draft save until the test releases it, so a change can land during the flush. */
  function deferNextSave() {
    const hold: { release?: () => void } = {};
    vi.mocked(bridge.save_draft).mockImplementationOnce((input) => new Promise((resolve) => { hold.release = () => resolve(host.save(input)); }));
    return hold;
  }
  const sendButton = () => waitFor(() => {
    const send = screen.getByRole("button", { name: "Send" });
    expect(send).toBeEnabled();
    return send;
  });

  it("sends the roster the user saw at activation, not one that landed during the draft flush", async () => {
    seedGroup();
    render(<App />);
    const textarea = await screen.findByRole<HTMLTextAreaElement>("textbox", { name: "Message" });
    const save = deferNextSave();
    fireEvent.change(textarea, { target: { value: "Saturday works" } });
    fireEvent.click(await sendButton());
    await waitFor(() => expect(save.release).toBeDefined());
    host.setGroupRoster(GROUP, [ALEX, SAM, OTHER, NEW], "4");
    broadcast();
    await act(async () => save.release!());
    await waitFor(() => expect(bridge.send_draft).toHaveBeenCalledTimes(1));
    expect(vi.mocked(bridge.send_draft).mock.calls[0][0]).toMatchObject({ expectedMemberRevision: "3" });
  });

  it("holds the send, and keeps the draft, when a member change starts during the draft flush", async () => {
    seedGroup();
    render(<App />);
    const textarea = await screen.findByRole<HTMLTextAreaElement>("textbox", { name: "Message" });
    const save = deferNextSave();
    fireEvent.change(textarea, { target: { value: "Saturday works" } });
    fireEvent.click(await sendButton());
    await waitFor(() => expect(save.release).toBeDefined());
    host.requestGroupMemberChange({ conversationId: GROUP, action: "add", member: NEW });
    broadcast();
    await act(async () => save.release!());
    await waitFor(() => expect(document.getElementById("composer-group-member-sending")).toBeInTheDocument());
    expect(bridge.send_draft).not.toHaveBeenCalled();
    expect(textarea).toHaveValue("Saturday works");
  });

  it("closes the group details when the user moves to another group, so a confirmation cannot act on the first group", async () => {
    seedGroup();
    seedSecondGroup();
    render(<App />);
    await openDetails();
    fireEvent.click(removeButton(SAM));
    expect(document.getElementById("group-member-remove-confirmation")).toBeInTheDocument();
    fireEvent.click(screen.getByText("Second crew"));
    await waitFor(() => expect(document.getElementById("group-details-dialog")).toBeNull());
    expect(bridge.request_group_member_change).not.toHaveBeenCalled();
    await openDetails();
    expect(document.getElementById("group-member-remove-confirmation")).toBeNull();
    expect(document.querySelector("[data-recipient-id]")).toBeNull();
  });

  it("closes the group details when the app locks, and does not reopen them on unlock", async () => {
    seedGroup();
    render(<App />);
    await openDetails();
    const load = host.load;
    host.load = (id?: string) => ({ ...load(id), encryption: { ...load(id).encryption, state: "locked" } } as ReturnType<Host["load"]>);
    broadcast();
    await waitFor(() => expect(document.getElementById("group-details-dialog")).toBeNull());
    host.load = load;
    broadcast();
    await waitFor(() => expect(document.getElementById("header-group-details")).toBeInTheDocument());
    expect(document.getElementById("group-details-dialog")).toBeNull();
  });

  it("keeps the conversation the user moved to loaded when a member-change request for the previous one completes", async () => {
    seedGroup();
    render(<App />);
    await openDetails();
    const release: { fn?: () => void } = {};
    vi.mocked(bridge.request_group_member_change).mockImplementationOnce((input) => new Promise((resolve) => { release.fn = () => resolve(host.requestGroupMemberChange(input) as never); }));
    fireEvent.click(removeButton(SAM));
    fireEvent.click(document.getElementById("group-member-remove-confirm")!);
    await waitFor(() => expect(release.fn).toBeDefined());
    fireEvent.click(document.getElementById("group-details-close")!);
    fireEvent.click(screen.getByText("River"));
    await waitFor(() => expect(screen.getByText("Hello from River")).toBeInTheDocument());
    await act(async () => release.fn!());
    await waitFor(() => expect(bridge.request_group_member_change).toHaveBeenCalledTimes(1));
    expect(screen.getByText("Hello from River")).toBeInTheDocument();
  });

  it("keeps focus in the number the user is discarding when the header's close is pressed", async () => {
    seedGroup();
    render(<App />);
    fireEvent.click(await headerAddButton());
    fireEvent.click(document.querySelector('[data-add-people-action="new-group"]')!);
    await screen.findByLabelText("Recipients");
    // The rail remounts once the session starts: the field is read again, not kept from before.
    act(() => screen.getByLabelText("Recipients").focus());
    fireEvent.change(screen.getByLabelText("Recipients"), { target: { value: NEW } });
    const header = await headerAddButton();
    // A real mouse press: its default action moves focus to the header unless the press is cancelled.
    const focusMoves = fireEvent.mouseDown(header);
    if (focusMoves) header.focus();
    expect(focusMoves).toBe(false);
    expect(screen.getByLabelText("Recipients")).toHaveFocus();
  });
});

describe("final fix C2: closing discards the uncommitted number", () => {
  /** A number another conversation already has, typed into an open session and not committed. */
  const TYPED = "+12025550100";
  const LATER = "+12025550166";

  /** Opens the add-people session on the group and types a number into its field, without committing it. */
  async function openSessionWithTyped(address: string) {
    fireEvent.click(await headerAddButton());
    fireEvent.click(document.querySelector('[data-add-people-action="new-group"]')!);
    await screen.findByLabelText("Recipients");
    act(() => screen.getByLabelText("Recipients").focus());
    fireEvent.change(screen.getByLabelText("Recipients"), { target: { value: address } });
    return screen.getByLabelText("Recipients");
  }

  /** Nothing was committed for the number: no save carries it, and the draft is still the group's. */
  function expectNothingCommitted(address: string) {
    expect(vi.mocked(bridge.save_draft).mock.calls.some(([saved]) => saved.recipientIds.includes(address))).toBe(false);
    expect([...host.drafts.values()].some((draft) => draft.recipientIds.includes(address))).toBe(false);
    expect(host.drafts.get(GROUP)?.recipientIds).not.toContain(address);
  }

  it("discards the number when the rail's close button is pressed, with the press's real focus transfer", async () => {
    seedGroup();
    render(<App />);
    await openSessionWithTyped(TYPED);
    const close = document.getElementById("recipient-panel-close")!;
    if (fireEvent.mouseDown(close)) close.focus();
    fireEvent.click(close);
    await waitFor(() => expect(document.getElementById("draft-recipients")).toBeNull());
    expectNothingCommitted(TYPED);
  });

  it("discards the number when Escape closes the rail", async () => {
    seedGroup();
    render(<App />);
    const input = await openSessionWithTyped(TYPED);
    fireEvent.keyDown(input, { key: "Escape" });
    await waitFor(() => expect(document.getElementById("draft-recipients")).toBeNull());
    expectNothingCommitted(TYPED);
  });

  it("discards the number when the header's close is pressed, with the press's real focus transfer", async () => {
    seedGroup();
    render(<App />);
    await openSessionWithTyped(TYPED);
    const header = await headerAddButton();
    if (fireEvent.mouseDown(header)) header.focus();
    fireEvent.click(header);
    await waitFor(() => expect(document.getElementById("draft-recipients")).toBeNull());
    expectNothingCommitted(TYPED);
  });

  it("keeps the field empty when a close is refused, and a later blur with a newly typed number still commits", async () => {
    seedGroup();
    render(<App />);
    await openSessionWithTyped(TYPED);
    vi.mocked(bridge.end_compose_intent).mockRejectedValueOnce({ code: "invalid-request", message: "busy" });
    const close = document.getElementById("recipient-panel-close")!;
    if (fireEvent.mouseDown(close)) close.focus();
    fireEvent.click(close);
    await waitFor(() => expect(screen.getByText("Can't close yet. Your message is kept. Try again in a moment.")).toBeInTheDocument());
    expect(document.getElementById("draft-recipients")).toBeInTheDocument();
    expect(screen.getByLabelText("Recipients")).toHaveValue("");
    fireEvent.change(screen.getByLabelText("Recipients"), { target: { value: LATER } });
    act(() => screen.getByRole("textbox", { name: "Message" }).focus());
    await waitFor(() => expect(document.querySelector(`[data-recipient-id="${LATER}"]`)).toBeInTheDocument());
  });
});

describe("final fix C4: the begin path", () => {
  it("keeps the conversation the user moved to loaded when a begin for the previous one succeeds, and ends that intent", async () => {
    seedGroup();
    render(<App />);
    const begin: { release?: () => void } = {};
    vi.mocked(bridge.begin_compose_intent).mockImplementationOnce((input) => new Promise((resolve) => { begin.release = () => resolve(host.beginComposeIntent(input) as never); }));
    fireEvent.click(await headerAddButton());
    fireEvent.click(document.querySelector('[data-add-people-action="new-group"]')!);
    await waitFor(() => expect(begin.release).toBeDefined());
    fireEvent.click(screen.getByRole("button", { name: /^River/ }));
    await waitFor(() => expect(screen.getByText("Hello from River")).toBeInTheDocument());
    const loadsBefore = vi.mocked(bridge.load_state).mock.calls.length;
    await act(async () => begin.release!());
    await waitFor(() => expect(bridge.end_compose_intent).toHaveBeenCalledWith(expect.objectContaining({ conversationId: GROUP })));
    expect(screen.getByText("Hello from River")).toBeInTheDocument();
    // No explicit refresh of the conversation the user left: the completion reloads only what is selected now.
    expect(vi.mocked(bridge.load_state).mock.calls.slice(loadsBefore).some(([id]) => id === GROUP)).toBe(false);
    fireEvent.click(screen.getByRole("button", { name: /^Weekend crew/ }));
    await waitFor(() => expect(document.querySelector("[data-header-title]")).toHaveTextContent("Weekend crew"));
    // The revisit shows no rail: the group's row has no intent, and no session waits on it.
    await waitFor(() => expect(document.getElementById("draft-recipients")).toBeNull());
  });
});

describe("correction round: begin, queue, projection and rows", () => {
  /**
   * Holds the next load of `id` until the test releases it. The App loads through bridge.load_state, so the hold
   * wraps the spy and leaves every other load as the host answers it.
   */
  function holdNextLoad(id: string) {
    const hold: { arm: boolean; release?: () => void; held?: Promise<void> } = { arm: true };
    const real = vi.mocked(bridge.load_state).getMockImplementation()!;
    vi.mocked(bridge.load_state).mockImplementation(async (...args) => {
      if (args[0] === id && hold.arm) {
        hold.arm = false;
        await new Promise<void>((resolve) => { hold.release = resolve; });
      }
      return real(...args);
    });
    return hold;
  }

  it("ends an abandoned begin once when the user leaves during the refresh that follows it, and keeps the new conversation loaded", async () => {
    seedGroup();
    render(<App />);
    const begin: { release?: () => void } = {};
    vi.mocked(bridge.begin_compose_intent).mockImplementationOnce((input) => new Promise((resolve) => { begin.release = () => resolve(host.beginComposeIntent(input) as never); }));
    fireEvent.click(await headerAddButton());
    fireEvent.click(document.querySelector('[data-add-people-action="new-group"]')!);
    await waitFor(() => expect(begin.release).toBeDefined());
    const hold = holdNextLoad(GROUP);
    act(() => begin.release!());
    await waitFor(() => expect(hold.release).toBeDefined());
    fireEvent.click(screen.getByRole("button", { name: /^River/ }));
    // The follow-up refresh for the group is still in flight, so River's own load queues behind it: release it now.
    await act(async () => hold.release!());
    await waitFor(() => expect(vi.mocked(bridge.end_compose_intent).mock.calls.filter(([input]) => input.conversationId === GROUP)).toHaveLength(1));
    await waitFor(() => expect(screen.getByText("Hello from River")).toBeInTheDocument());
    fireEvent.click(screen.getByRole("button", { name: /^Weekend crew/ }));
    await waitFor(() => expect(document.querySelector("[data-header-title]")).toHaveTextContent("Weekend crew"));
    await waitFor(() => expect(document.getElementById("draft-recipients")).toBeNull());
    expect(vi.mocked(bridge.end_compose_intent).mock.calls.filter(([input]) => input.conversationId === GROUP)).toHaveLength(1);
  });

  it("does not end a replacement draft when leaving during the begin refresh", async () => {
    seedGroup();
    render(<App />);
    const begin: { release?: () => void } = {};
    vi.mocked(bridge.begin_compose_intent).mockImplementationOnce((input) => new Promise((resolve) => { begin.release = () => resolve(host.beginComposeIntent(input) as never); }));
    fireEvent.click(await headerAddButton());
    fireEvent.click(document.querySelector('[data-add-people-action="new-group"]')!);
    await waitFor(() => expect(begin.release).toBeDefined());
    const hold = holdNextLoad(GROUP);
    act(() => begin.release!());
    await waitFor(() => expect(hold.release).toBeDefined());
    const replacement = { ...host.drafts.get(GROUP)!, id: "replacement-draft", text: "replacement", recipientIds: [NEW], revision: "1" };
    host.drafts.set(GROUP, replacement);
    act(() => listeners.drafts?.(replacement));
    fireEvent.click(screen.getByRole("button", { name: /^River/ }));
    await act(async () => hold.release!());
    await waitFor(() => expect(screen.getByText("Hello from River")).toBeInTheDocument());
    expect(vi.mocked(bridge.end_compose_intent).mock.calls.some(([input]) => input.id === replacement.id)).toBe(false);
    expect(host.drafts.get(GROUP)).toEqual(replacement);
  });

  it("refreshes the conversation the user is on when a completion queued during a refresh starts", async () => {
    seedGroup();
    render(<App />);
    await headerAddButton();
    const hold = holdNextLoad(GROUP);
    act(() => {
      for (const listener of [...listeners.hintListeners]) listener();
    });
    await waitFor(() => expect(hold.release).toBeDefined());
    // A completion for the group arrives while its refresh is in flight: it is queued, and the user moves on before it starts.
    const release: { fn?: () => void } = {};
    vi.mocked(bridge.request_group_member_change).mockImplementationOnce((input) => new Promise((resolve) => { release.fn = () => resolve(host.requestGroupMemberChange(input) as never); }));
    await openDetails();
    fireEvent.click(removeButton(SAM));
    fireEvent.click(document.getElementById("group-member-remove-confirm")!);
    await waitFor(() => expect(release.fn).toBeDefined());
    fireEvent.click(document.getElementById("group-details-close")!);
    await act(async () => release.fn!());
    vi.spyOn(bridge, "search_local").mockImplementation(async ({ query }) => ({
      query, items: [{ kind: "message", conversationId: "river", messageId: "m-river", title: "River", snippet: "Hello from River", timestamp: "now" }],
      indexState: "ready", hasMore: { conversation: false, message: false, contact: false },
    }));
    vi.spyOn(bridge, "load_message_window").mockResolvedValue({
      conversationId: "river", messages: host.conversations.find(c => c.id === "river")!.messages, hasOlder: false, hasNewer: false,
    });
    fireEvent.change(screen.getByRole("combobox", { name: "Search Peppy" }), { target: { value: "river" } });
    await waitFor(() => expect(document.querySelector('[data-search-hit="message-river-m-river"]')).toBeInTheDocument());
    fireEvent.click(document.querySelector<HTMLElement>('[data-search-hit="message-river-m-river"]')!);
    await waitFor(() => expect(bridge.load_message_window).toHaveBeenCalledWith({ direction: "around", conversationId: "river", messageId: "m-river" }));
    vi.mocked(bridge.load_state).mockClear();
    await act(async () => hold.release!());
    await waitFor(() => expect(bridge.load_state).toHaveBeenCalledWith("river", undefined, expect.anything()));
    expect(vi.mocked(bridge.load_state).mock.calls.some(([id]) => id === GROUP)).toBe(false);
  });

  it("does not reopen the details when the selected row loses its group projection and gets it back", async () => {
    seedGroup();
    render(<App />);
    await openDetails();
    const row = host.conversations.find((conversation) => conversation.id === GROUP)!;
    const group = row.group;
    row.group = undefined;
    broadcast();
    await waitFor(() => expect(document.getElementById("group-details-dialog")).toBeNull());
    row.group = group;
    broadcast();
    await waitFor(() => expect(document.getElementById("header-group-details")).toBeInTheDocument());
    expect(document.getElementById("group-details-dialog")).toBeNull();
  });

  it("holds the local refusal until older server results are dismissed and refreshed", async () => {
    seedGroup({ memberChanges: [
      { requestId: "r-old", action: "add", member: NEW, state: "not_done", reason: "busy" },
      { requestId: "r-unknown", action: "add", member: NEW, state: "unknown" },
    ] });
    render(<App />);
    await openDetails();
    vi.mocked(bridge.request_group_member_change).mockResolvedValueOnce({ accepted: false, reason: "rejected" });
    commitAddress(NEW);
    fireEvent.keyDown(addForm(), { key: "Enter" });
    await waitFor(() => expect(document.querySelector('[data-member-change-dismiss="local-refusal"]')).toBeInTheDocument());
    expect(document.querySelectorAll(`[id="group-member-pending-${NEW}"]`)).toHaveLength(1);
    const held = new Map<string, () => void>();
    vi.mocked(bridge.dismiss_group_member_change).mockImplementation((id) => new Promise((resolve) => {
      held.set(id, () => { host.dismissGroupMemberChange(id); resolve(); });
    }));
    const dismiss = document.querySelector<HTMLButtonElement>('[data-member-change-dismiss="local-refusal"]')!;
    act(() => dismiss.focus());
    fireEvent.click(dismiss);
    await waitFor(() => expect(bridge.dismiss_group_member_change).toHaveBeenCalledWith("r-old"));
    expect(bridge.dismiss_group_member_change).toHaveBeenCalledWith("r-unknown");
    expect(dismiss).toHaveAttribute("aria-disabled", "true");
    expect(dismiss).toHaveFocus();
    expect(document.querySelector('[data-member-change-dismiss="r-old"]')).toBeNull();
    fireEvent.click(dismiss);
    expect(bridge.dismiss_group_member_change).toHaveBeenCalledTimes(2);
    await act(async () => held.get("r-old")!());
    expect(dismiss).toHaveAttribute("aria-disabled", "true");
    expect(document.querySelector('[data-member-change-dismiss="r-unknown"]')).toBeNull();
    const refreshHold = holdNextLoad(GROUP);
    await act(async () => held.get("r-unknown")!());
    await waitFor(() => expect(refreshHold.release).toBeDefined());
    expect(document.querySelector('[data-member-change-dismiss="local-refusal"]')).toBe(dismiss);
    expect(document.querySelector('[data-member-change-dismiss="r-unknown"]')).toBeNull();
    await act(async () => refreshHold.release!());
    await waitFor(() => expect(document.getElementById(`group-member-pending-${NEW}`)).toBeNull());
    expect(addInput()).toHaveFocus();
  });

  it("shows a new sending retry while old results are dismissing", async () => {
    seedGroup({ memberChanges: [{ requestId: "r-old", action: "add", member: NEW, state: "unknown" }] });
    render(<App />);
    await openDetails();
    vi.mocked(bridge.request_group_member_change).mockResolvedValueOnce({ accepted: false, reason: "rejected" });
    commitAddress(NEW);
    fireEvent.keyDown(addForm(), { key: "Enter" });
    await waitFor(() => expect(document.querySelector('[data-member-change-dismiss="local-refusal"]')).toBeInTheDocument());
    const held: { release?: () => void } = {};
    vi.mocked(bridge.dismiss_group_member_change).mockImplementationOnce(id => new Promise(resolve => {
      held.release = () => { host.dismissGroupMemberChange(id); resolve(); };
    }));
    fireEvent.click(document.querySelector('[data-member-change-dismiss="local-refusal"]')!);
    await waitFor(() => expect(held.release).toBeDefined());
    expect(addInput()).toBeInTheDocument();
    commitAddress(NEW);
    fireEvent.keyDown(addForm(), { key: "Enter" });
    await waitFor(() => expect(document.getElementById(`group-member-pending-${NEW}`)).toHaveAttribute("data-member-change-state", "sending"));
    await act(async () => held.release!());
    await waitFor(() => expect(bridge.dismiss_group_member_change).toHaveBeenCalledTimes(1));
    expect(document.getElementById(`group-member-pending-${NEW}`)).toHaveAttribute("data-member-change-state", "sending");
  });

  it("does not steal focus or clear a new chip after a delayed dismissal", async () => {
    seedGroup({ memberChanges: [{ requestId: "r-old", action: "add", member: NEW, state: "unknown" }] });
    render(<App />);
    await openDetails();
    vi.mocked(bridge.request_group_member_change).mockResolvedValueOnce({ accepted: false, reason: "rejected" });
    commitAddress(NEW);
    fireEvent.keyDown(addForm(), { key: "Enter" });
    await waitFor(() => expect(document.querySelector('[data-member-change-dismiss="local-refusal"]')).toBeInTheDocument());
    const held: { release?: () => void } = {};
    vi.mocked(bridge.dismiss_group_member_change).mockImplementationOnce(id => new Promise(resolve => {
      held.release = () => { host.dismissGroupMemberChange(id); resolve(); };
    }));
    const dismiss = document.querySelector<HTMLButtonElement>('[data-member-change-dismiss="local-refusal"]')!;
    act(() => dismiss.focus());
    fireEvent.click(dismiss);
    await waitFor(() => expect(held.release).toBeDefined());
    expect(addInput()).toBeInTheDocument();
    commitAddress(NEW);
    const close = document.getElementById("group-details-close")!;
    act(() => close.focus());
    await act(async () => held.release!());
    await waitFor(() => expect(document.querySelector('[data-member-change-dismiss="local-refusal"]')).toBeNull());
    expect(close).toHaveFocus();
    expect(document.getElementById("group-member-add-chip")).toHaveTextContent("202");
  });

  it("does not move focus after a pending dismissal's dialog closes", async () => {
    seedGroup({ memberChanges: [{ requestId: "r-old", action: "add", member: NEW, state: "unknown" }] });
    render(<App />);
    await openDetails();
    vi.mocked(bridge.request_group_member_change).mockResolvedValueOnce({ accepted: false, reason: "rejected" });
    commitAddress(NEW);
    fireEvent.keyDown(addForm(), { key: "Enter" });
    const dismiss = await waitFor(() => {
      const button = document.querySelector<HTMLButtonElement>('[data-member-change-dismiss="local-refusal"]');
      expect(button).toBeInTheDocument();
      return button!;
    });
    const held: { release?: () => void } = {};
    vi.mocked(bridge.dismiss_group_member_change).mockImplementationOnce(id => new Promise(resolve => {
      held.release = () => { host.dismissGroupMemberChange(id); resolve(); };
    }));
    fireEvent.click(dismiss);
    await waitFor(() => expect(held.release).toBeDefined());
    fireEvent.click(document.getElementById("group-details-close")!);
    const opener = document.getElementById("header-group-details");
    expect(opener).toHaveFocus();
    const deletes = vi.spyOn(Set.prototype, "delete");
    await act(async () => held.release!());
    await waitFor(() => expect(host.dismissedMemberChanges).toContain("r-old"));
    expect(opener).toHaveFocus();
    expect(deletes.mock.calls.some(([value]) => value === NEW)).toBe(false);
    deletes.mockRestore();
  });
});

describe("final fix C: rows for one member, menu keys", () => {
  it("shows one pending row for an absent member with several results, with unique ids", async () => {
    seedGroup({ memberChanges: [
      { requestId: "r-1", action: "add", member: NEW, state: "not_done", reason: "busy" },
      { requestId: "r-2", action: "add", member: NEW, state: "not_done", reason: "expired" },
    ] });
    render(<App />);
    await openDetails();
    expect(document.querySelectorAll(`[id="group-member-pending-${NEW}"]`)).toHaveLength(1);
    expect(document.querySelectorAll(`[id="group-member-change-detail-${NEW}"]`)).toHaveLength(1);
    expect(document.querySelectorAll("[data-member-change-dismiss]")).toHaveLength(1);
  });

  it("dismisses every result for that member, and a sending change shows over the older results", async () => {
    seedGroup({ memberChanges: [
      { requestId: "r-1", action: "add", member: NEW, state: "not_done", reason: "busy" },
      { requestId: "r-2", action: "add", member: NEW, state: "sending" },
    ] });
    render(<App />);
    await openDetails();
    expect(document.getElementById(`group-member-pending-${NEW}`)).toHaveAttribute("data-member-change-state", "sending");
    host.settleGroupMemberChange("r-2", { state: "not_done", reason: "rejected" });
    broadcast();
    await waitFor(() => expect(document.getElementById(`group-member-pending-${NEW}`)).toHaveAttribute("data-member-change-state", "not_done"));
    fireEvent.click(document.querySelector<HTMLButtonElement>("[data-member-change-dismiss]")!);
    await waitFor(() => expect(bridge.dismiss_group_member_change).toHaveBeenCalledWith("r-1"));
    expect(bridge.dismiss_group_member_change).toHaveBeenCalledWith("r-2");
  });
});

describe("final fix C: header menu keys", () => {
  it("opens on the first item again after an ArrowUp open", async () => {
    seedGroup();
    render(<App />);
    const button = await headerAddButton();
    fireEvent.keyDown(button, { key: "ArrowUp" });
    expect(document.activeElement).toBe(document.querySelector('[data-add-people-action="new-group"]'));
    fireEvent.keyDown(document.activeElement!, { key: "Escape" });
    fireEvent.click(button);
    expect(document.activeElement).toBe(document.querySelector('[data-add-people-action="this-group"]'));
  });

  it("returns focus to the header button when Tab leaves the menu, so focus continues from the trigger", async () => {
    seedGroup();
    render(<App />);
    const button = await headerAddButton();
    fireEvent.click(button);
    fireEvent.keyDown(document.activeElement!, { key: "Tab" });
    expect(document.getElementById("header-add-people-menu")).toBeNull();
    expect(document.activeElement).toBe(button);
  });
});

describe("fix round 2", () => {
  it("counts one phone on two SIMs as one phone: its unhealthy link shows the note and disables the controls", async () => {
    seedGroup();
    host.gateways = [{ ...MMS_SIM, id: GATEWAY, simId: "sim-2" }, { ...MMS_SIM, id: GATEWAY, simId: "sim-1" }];
    const load = host.load;
    host.load = (id?: string) => ({
      ...load(id),
      rcsStatus: { gateways: [{ gatewayId: GATEWAY, state: "linked", current: true, available: false, healthy: false, phoneResponsive: false, observedAtMs: "0", capabilityRevision: "1", expiresAtMs: String(Date.now() + 60_000) }], eligibilities: [] },
    } as ReturnType<Host["load"]>);
    render(<App />);
    await openDetails();
    expect(document.getElementById("group-member-change-note")).toHaveTextContent(peppyCopy.group_member_change_link_note);
    expect(submitButton()).toHaveAttribute("aria-disabled", "true");
    expect(removeButton(SAM)).toHaveAttribute("aria-disabled", "true");
  });

  it("disables submit and remove, with the wait note, while the group is settling with no change in flight", async () => {
    seedGroup({ memberChangeSettling: true });
    render(<App />);
    await openDetails();
    expect(submitButton()).toHaveAttribute("aria-disabled", "true");
    expect(removeButton(SAM)).toHaveAttribute("aria-disabled", "true");
    expect(noteText()).toBe(peppyCopy.group_member_change_wait);
  });

  it("keeps focus where the user put it when leaving the field commits a typed number", async () => {
    seedGroup();
    render(<App />);
    await openDetails();
    const input = addInput();
    act(() => input.focus());
    fireEvent.change(input, { target: { value: NEW } });
    const close = document.getElementById("group-details-close")!;
    act(() => close.focus());
    await waitFor(() => expect(document.querySelector(`[data-recipient-id="${NEW}"]`)).toBeInTheDocument());
    expect(document.activeElement).toBe(close);
  });

  it("names Dismiss by its visible text, with the row's change as its description", async () => {
    seedGroup({ memberChanges: [{ requestId: "r-unknown", action: "remove", member: SAM, state: "unknown" }] });
    render(<App />);
    await openDetails();
    const dismiss = document.querySelector<HTMLButtonElement>('[data-member-change-dismiss="r-unknown"]')!;
    expect(dismiss).toHaveAccessibleName(peppyCopy.help_dismiss);
    expect(dismiss.getAttribute("aria-describedby")).toContain(`group-member-change-detail-${SAM}`);
  });

  it("moves focus to the row's open-contact button when a dismiss on a row without a remove button leaves the row", async () => {
    seedGroup({ canChangeMembers: false, memberChanges: [{ requestId: "r-unknown", action: "remove", member: SAM, state: "unknown" }] });
    render(<App />);
    await openDetails();
    fireEvent.click(document.querySelector<HTMLButtonElement>('[data-member-change-dismiss="r-unknown"]')!);
    await waitFor(() => expect(document.querySelector(`[data-member-change-dismiss="r-unknown"]`)).toBeNull());
    expect(document.activeElement).toBe(rowOf(SAM)?.querySelector("button.group-member-row"));
  });

  it("moves focus to the dialog's close button when a dismissed pending add has no add field to go to", async () => {
    seedGroup({ canChangeMembers: false, memberChanges: [{ requestId: "r-refused", action: "add", member: NEW, state: "not_done", reason: "busy" }] });
    render(<App />);
    await openDetails();
    fireEvent.click(document.querySelector<HTMLButtonElement>('[data-member-change-dismiss="r-refused"]')!);
    expect(document.activeElement).toBe(document.getElementById("group-details-close"));
  });
});

describe("fix round 1: entries outside a capable group", () => {
  it("shows a not_done, an unknown and a sending entry, with Dismiss, when the group can no longer change members", async () => {
    seedGroup({
      canChangeMembers: false,
      memberChanges: [
        { requestId: "r-unknown", action: "remove", member: SAM, state: "unknown" },
        { requestId: "r-refused", action: "add", member: NEW, state: "not_done", reason: "busy" },
        { requestId: "r-sending", action: "add", member: THIRD, state: "sending" },
      ],
      memberChangeSettling: true,
    });
    render(<App />);
    await openDetails();
    expect(document.getElementById(`group-member-change-detail-${SAM}`)).toHaveTextContent(fillName(peppyCopy.group_member_change_unknown_detail_remove, SAM));
    expect(document.getElementById(`group-member-pending-${NEW}`)).toHaveAttribute("data-member-change-state", "not_done");
    expect(document.getElementById(`group-member-pending-${THIRD}`)).toHaveAttribute("data-member-change-state", "sending");
    expect(document.getElementById("group-member-add")).toBeNull();
    expect(document.querySelector("[data-member-remove]")).toBeNull();

    fireEvent.click(document.querySelector<HTMLButtonElement>('[data-member-change-dismiss="r-refused"]')!);
    expect(bridge.dismiss_group_member_change).toHaveBeenCalledWith("r-refused");
  });

  it("lists the same entries when the composer's Review opens the dialog", async () => {
    seedGroup({ canChangeMembers: false, memberChanges: [{ requestId: "r-refused", action: "add", member: NEW, state: "not_done", reason: "rejected" }] });
    render(<App />);
    const review = await waitFor(() => {
      const found = screen.getByRole("button", { name: peppyCopy.group_member_change_review_label });
      return found;
    });
    fireEvent.click(review);
    await waitFor(() => expect(document.getElementById("group-details-dialog")).toBeInTheDocument());
    expect(document.getElementById(`group-member-pending-${NEW}`)).toBeInTheDocument();
  });
});

describe("fix round 1: rejected requests", () => {
  it("shows the send-failure line under the add field and keeps the chip", async () => {
    seedGroup();
    render(<App />);
    await openDetails();
    vi.mocked(bridge.request_group_member_change).mockRejectedValueOnce(new Error("keys unavailable"));
    commitAddress(NEW);
    fireEvent.keyDown(addForm(), { key: "Enter" });
    await waitFor(() => expect(document.getElementById("group-member-add-error")).toHaveTextContent(peppyCopy.group_member_change_not_sent));
    expect(document.getElementById("group-member-add-error")).toHaveAttribute("role", "alert");
    expect(document.querySelector(`[data-recipient-id="${NEW}"]`)).toBeInTheDocument();
  });

  it("shows the send-failure as the removal's own row, with its dismiss", async () => {
    seedGroup();
    render(<App />);
    await openDetails();
    vi.mocked(bridge.request_group_member_change).mockRejectedValueOnce(new Error("keys unavailable"));
    fireEvent.click(removeButton(SAM));
    fireEvent.click(document.getElementById("group-member-remove-confirm")!);
    await waitFor(() => expect(document.getElementById(`group-member-change-detail-${SAM}`)).toHaveTextContent(peppyCopy.group_member_change_not_sent));
    expect(rowOf(SAM)?.querySelector("[data-member-change-state]")).toHaveTextContent(peppyCopy.group_member_change_not_removed);
    expect(rowOf(SAM)?.querySelector("[data-member-change-dismiss]")).toBeInTheDocument();
  });

  it("drops the send-failure once a sending entry for that member appears", async () => {
    seedGroup();
    render(<App />);
    await openDetails();
    vi.mocked(bridge.request_group_member_change).mockImplementationOnce(async (input) => {
      host.requestGroupMemberChange(input);
      throw new Error("timeout");
    });
    fireEvent.click(removeButton(SAM));
    fireEvent.click(document.getElementById("group-member-remove-confirm")!);
    await waitFor(() => expect(rowOf(SAM)?.querySelector('[data-member-change-state="sending"]')).toBeInTheDocument());
    await waitFor(() => expect(screen.queryByText(peppyCopy.group_member_change_not_sent)).toBeNull());
  });

  it("keeps the row and shows no message when a dismiss is rejected", async () => {
    seedGroup({ memberChanges: [{ requestId: "r-unknown", action: "remove", member: SAM, state: "unknown" }] });
    render(<App />);
    await openDetails();
    vi.mocked(bridge.dismiss_group_member_change).mockRejectedValueOnce(new Error("busy"));
    fireEvent.click(document.querySelector<HTMLButtonElement>('[data-member-change-dismiss="r-unknown"]')!);
    await waitFor(() => expect(bridge.dismiss_group_member_change).toHaveBeenCalledWith("r-unknown"));
    expect(document.getElementById(`group-member-change-detail-${SAM}`)).toBeInTheDocument();
    expect(screen.queryByText(peppyCopy.group_member_change_not_sent)).toBeNull();
  });

  it("keeps another person's chip when a refused add is dismissed", async () => {
    seedGroup();
    render(<App />);
    await openDetails();
    vi.mocked(bridge.request_group_member_change).mockResolvedValueOnce({ accepted: false, reason: "busy" });
    commitAddress(NEW);
    fireEvent.keyDown(addForm(), { key: "Enter" });
    await waitFor(() => expect(document.getElementById(`group-member-pending-${NEW}`)).toBeInTheDocument());
    fireEvent.click(document.querySelector<HTMLButtonElement>('[data-recipient-remove]')!);
    commitAddress("+12025550166");
    fireEvent.click(document.querySelector<HTMLButtonElement>('[data-member-change-dismiss="local-refusal"]')!);
    expect(document.querySelector('[data-recipient-id="+12025550166"]')).toBeInTheDocument();
  });
});

describe("fix round 1: request guard and settling", () => {
  it("makes no second request while the first is still pending", async () => {
    seedGroup();
    render(<App />);
    await openDetails();
    let finish!: () => void;
    vi.mocked(bridge.request_group_member_change).mockImplementationOnce(() => new Promise((resolve) => { finish = () => resolve({ accepted: true, requestId: "r-first" }); }));
    commitAddress(NEW);
    act(() => {
      fireEvent.submit(addForm());
      fireEvent.submit(addForm());
    });
    expect(bridge.request_group_member_change).toHaveBeenCalledTimes(1);
    await act(async () => finish());
  });

  it("shows Updating for an accepted change that settled before the next snapshot", async () => {
    seedGroup();
    render(<App />);
    await openDetails();
    vi.mocked(bridge.request_group_member_change).mockImplementationOnce(async (input) => {
      const result = host.requestGroupMemberChange(input) as { accepted: true; requestId: string };
      host.settleGroupMemberChange(result.requestId, "done");
      return result;
    });
    commitAddress(NEW);
    fireEvent.keyDown(addForm(), { key: "Enter" });
    await waitFor(() => expect(document.getElementById(`group-member-pending-${NEW}`)).toHaveTextContent(peppyCopy.group_member_change_settling));
  });

  it("closes an open removal confirmation when the group stops allowing changes, and does not reopen it", async () => {
    seedGroup();
    render(<App />);
    await openDetails();
    fireEvent.click(removeButton(SAM));
    expect(document.getElementById("group-member-remove-confirmation")).toBeInTheDocument();
    host.setGroupCanChangeMembers(GROUP, false);
    broadcast();
    await waitFor(() => expect(document.getElementById("group-member-remove-confirmation")).toBeNull());
    host.setGroupCanChangeMembers(GROUP, true);
    broadcast();
    await waitFor(() => expect(removeButton(SAM)).toBeInTheDocument());
    expect(document.getElementById("group-member-remove-confirmation")).toBeNull();
  });

  it("closes the removal confirmation when the member leaves the roster, and does not reopen it when they return", async () => {
    seedGroup();
    render(<App />);
    await openDetails();
    fireEvent.click(removeButton(SAM));
    host.setGroupRoster(GROUP, [ALEX, OTHER], "4");
    broadcast();
    await waitFor(() => expect(document.getElementById("group-member-remove-confirmation")).toBeNull());
    host.setGroupRoster(GROUP, [ALEX, SAM, OTHER], "5");
    broadcast();
    await waitFor(() => expect(removeButton(SAM)).toBeInTheDocument());
    expect(document.getElementById("group-member-remove-confirmation")).toBeNull();
  });

  it("clears a stale refusal when a later removal is accepted", async () => {
    seedGroup();
    render(<App />);
    await openDetails();
    vi.mocked(bridge.request_group_member_change).mockResolvedValueOnce({ accepted: false, reason: "busy" });
    fireEvent.click(removeButton(SAM));
    fireEvent.click(document.getElementById("group-member-remove-confirm")!);
    await waitFor(() => expect(document.getElementById(`group-member-change-detail-${SAM}`)).toHaveTextContent(peppyCopy.group_member_change_reason_busy));
    fireEvent.click(removeButton(SAM));
    fireEvent.click(document.getElementById("group-member-remove-confirm")!);
    await waitFor(() => expect(rowOf(SAM)?.querySelector('[data-member-change-state="sending"]')).toBeInTheDocument());
    expect(screen.queryByText(peppyCopy.group_member_change_reason_busy)).toBeNull();
  });
});

describe("fix round 1: header menu state", () => {
  it("closes the add-people menu when writes pause", async () => {
    seedGroup();
    render(<App />);
    fireEvent.click(await headerAddButton());
    expect(document.getElementById("header-add-people-menu")).toBeInTheDocument();
    const load = host.load;
    host.load = (id?: string) => ({ ...load(id), writesPaused: true });
    broadcast();
    await waitFor(() => expect(document.getElementById("header-add-people-menu")).toBeNull());
    expect(document.getElementById("header-add-people")).toHaveAttribute("aria-expanded", "false");
  });

  it("closes the add-people menu when the user opens another conversation", async () => {
    seedGroup();
    render(<App />);
    fireEvent.click(await headerAddButton());
    expect(document.getElementById("header-add-people-menu")).toBeInTheDocument();
    fireEvent.click(screen.getByText("River"));
    await waitFor(() => expect(document.getElementById("header-add-people-menu")).toBeNull());
  });
});

describe("fix round 1: live regions and detail placement", () => {
  it("announces a repeated identical refusal again", async () => {
    seedGroup();
    render(<App />);
    await openDetails();
    const first = host.requestGroupMemberChange({ conversationId: GROUP, action: "remove", member: SAM }) as { requestId: string };
    broadcast();
    host.settleGroupMemberChange(first.requestId, { state: "not_done", reason: "busy" });
    broadcast();
    const alert = document.getElementById("group-member-change-alert")!;
    await waitFor(() => expect(alert).toHaveTextContent(peppyCopy.group_member_change_reason_busy));
    const firstNode = alert.querySelector("span");
    const second = host.requestGroupMemberChange({ conversationId: GROUP, action: "remove", member: SAM }) as { requestId: string };
    broadcast();
    host.settleGroupMemberChange(second.requestId, { state: "not_done", reason: "busy" });
    broadcast();
    await waitFor(() => expect(alert.querySelector("span")).not.toBe(firstNode));
    expect(alert.querySelector("span")).toHaveTextContent(`${peppyCopy.group_member_change_not_removed}. ${peppyCopy.group_member_change_reason_busy}`);
  });

  it("announces the sending change politely, then done once the roster shows it, and not again", async () => {
    seedGroup();
    render(<App />);
    await openDetails();
    const status = document.getElementById("group-member-change-status")!;
    const request = host.requestGroupMemberChange({ conversationId: GROUP, action: "add", member: NEW }) as { requestId: string };
    broadcast();
    await waitFor(() => expect(status).toHaveTextContent(fillName(peppyCopy.group_member_change_announce_sending_add, NEW)));
    host.settleGroupMemberChange(request.requestId, "done");
    broadcast();
    host.setGroupRoster(GROUP, [ALEX, SAM, OTHER, NEW], "4");
    broadcast();
    await waitFor(() => expect(status).toHaveTextContent(fillName(peppyCopy.group_member_change_announce_done_add, NEW)));
    const announced = status.querySelectorAll("span").length;
    broadcast();
    expect(status.querySelectorAll("span")).toHaveLength(announced);
  });

  it("keeps the change detail outside the open-contact button and describes the open and remove buttons with it", async () => {
    seedGroup({ memberChanges: [{ requestId: "r-unknown", action: "remove", member: SAM, state: "unknown" }] });
    render(<App />);
    await openDetails();
    const row = rowOf(SAM)!;
    const open = row.querySelector<HTMLButtonElement>("button.group-member-row")!;
    const detail = document.getElementById(`group-member-change-detail-${SAM}`)!;
    expect(open.contains(detail)).toBe(false);
    expect(open.getAttribute("aria-describedby")).toContain(`group-member-change-detail-${SAM}`);
    expect(removeButton(SAM).getAttribute("aria-describedby")).toContain(`group-member-change-detail-${SAM}`);
    expect(row).not.toHaveAttribute("aria-describedby");
  });

  it("gives a pending add its avatar, as roster rows have", async () => {
    seedGroup();
    host.requestGroupMemberChange({ conversationId: GROUP, action: "add", member: NEW });
    render(<App />);
    await openDetails();
    expect(document.getElementById(`group-member-pending-${NEW}`)!.querySelector(".group-member-avatar")).toBeInTheDocument();
  });

  it("uses a text dismiss link with the notice's name as its accessible name", async () => {
    seedGroup({ memberChanges: [{ requestId: "r-unknown", action: "remove", member: SAM, state: "unknown" }] });
    render(<App />);
    await openDetails();
    const dismiss = document.querySelector<HTMLButtonElement>('[data-member-change-dismiss="r-unknown"]')!;
    expect(dismiss).toHaveTextContent(peppyCopy.help_dismiss);
    expect(dismiss).not.toHaveAttribute("aria-label");
    expect(dismiss).toHaveClass("link-button");
  });

  it("does not submit when Enter is pressed on a chip's remove button, and makes no request", async () => {
    seedGroup();
    render(<App />);
    await openDetails();
    commitAddress(NEW);
    const chipRemove = await waitFor(() => {
      const found = document.querySelector<HTMLButtonElement>("[data-recipient-remove]");
      expect(found).toBeInTheDocument();
      return found!;
    });
    fireEvent.keyDown(chipRemove, { key: "Enter" });
    expect(bridge.request_group_member_change).not.toHaveBeenCalled();
  });

  it("moves focus to the submit button once a chip is added", async () => {
    seedGroup();
    render(<App />);
    await openDetails();
    act(() => addInput().focus());
    commitAddress(NEW);
    await waitFor(() => expect(document.activeElement).toBe(submitButton()));
  });

  it("labels the add field from its label element", async () => {
    seedGroup();
    render(<App />);
    await openDetails();
    expect(document.querySelector('label[for="group-member-add-input"]')).toHaveTextContent(peppyCopy.group_member_add_label);
  });

  it("shows the Send reason as the Send button's title during the hold", async () => {
    seedGroup();
    host.requestGroupMemberChange({ conversationId: GROUP, action: "add", member: NEW });
    render(<App />);
    await screen.findByRole<HTMLTextAreaElement>("textbox", { name: "Message" });
    expect(screen.getByRole("button", { name: "Send" })).toHaveAttribute("title", peppyCopy.composer_status_member_change_sending);
  });
});
