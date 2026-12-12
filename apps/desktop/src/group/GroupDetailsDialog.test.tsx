import "@testing-library/jest-dom/vitest";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { formatPhoneNumber } from "@peppy/desktop-ui";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { peppyCopy } from "../generated/peppyCopy";
import { fillCopy } from "./groupCopy";
import { GroupDetailsDialog, type GroupDetailsDialogProps, type GroupMemberChangeControls, type GroupNameChangeControls, groupConnection, orderGroupMembers } from "./GroupDetailsDialog";

const contacts: Record<string, string> = {
  "+15551230001": "Alex Rivera",
  "+15551230002": "Sam",
};
const contactName = (address: string) => contacts[address];

function renderDialog(overrides: Partial<GroupDetailsDialogProps["group"]> & Partial<Omit<GroupDetailsDialogProps, "group">> = {}) {
  const { onOpenContact = vi.fn(), onDismiss = vi.fn(), toneSeed = "conversation-1", name, members, state, ...rest } = overrides;
  const props: GroupDetailsDialogProps = {
    group: { name, members: members ?? ["+15551230001", "+15551230002", "+15551230003"], state: state ?? "live" },
    contactName,
    toneSeed,
    onOpenContact,
    onDismiss,
    ...rest,
  };
  const view = render(<GroupDetailsDialog {...props} />);
  return { ...view, onOpenContact, onDismiss };
}

describe("GroupDetailsDialog", () => {
  const originalShowModal = HTMLDialogElement.prototype.showModal;
  const originalClose = HTMLDialogElement.prototype.close;

  beforeEach(() => {
    HTMLDialogElement.prototype.showModal = vi.fn(function (this: HTMLDialogElement) { this.open = true; });
    HTMLDialogElement.prototype.close = vi.fn(function (this: HTMLDialogElement) { this.open = false; });
  });

  afterEach(() => {
    cleanup();
    HTMLDialogElement.prototype.showModal = originalShowModal;
    HTMLDialogElement.prototype.close = originalClose;
    vi.restoreAllMocks();
  });

  it("opens as a titled dialog with a single OK action", () => {
    const { container, onDismiss } = renderDialog({ name: "Weekend crew" });
    expect(container.querySelector("#group-details-dialog")).not.toBeNull();
    expect(screen.getByRole("dialog", { name: peppyCopy.group_details_title })).toBeInTheDocument();
    fireEvent.click(container.querySelector("#group-details-close")!);
    expect(onDismiss).toHaveBeenCalledTimes(1);
  });

  it("shows the name read-only and isolates it with bdi", () => {
    const { container } = renderDialog({ name: "  Weekend crew  " });
    const name = container.querySelector("[data-group-fact='name'] dd bdi");
    expect(name).toHaveTextContent("Weekend crew");
    expect(container.querySelectorAll("input, textarea, [contenteditable]")).toHaveLength(0);
  });

  it("says there is no name when the group is unnamed or the name is blank", () => {
    const { container } = renderDialog({ name: "   " });
    expect(container.querySelector("[data-group-fact='name'] dd")).toHaveTextContent(peppyCopy.group_details_name_none);
  });

  it("states RCS delivery and the phone-only pointer for a live group", () => {
    const { container } = renderDialog({ name: "Weekend crew", state: "live" });
    expect(container.querySelector("[data-group-connection]")).toHaveAttribute("data-group-connection", "rcs");
    expect(container.querySelector("#group-details-google-pointer")).toHaveTextContent("To rename or change members, use Google Messages on your phone.");
    expect(container.querySelector("#group-details-paused")).toBeNull();
  });

  it("keeps the pointer for a paused group and adds a status line", () => {
    const { container } = renderDialog({ state: "paused" });
    expect(container.querySelector("[data-group-connection]")).toHaveAttribute("data-group-connection", "paused");
    expect(container.querySelector("#group-details-paused")).toHaveAttribute("role", "status");
    expect(container.querySelector("#group-details-paused")).toHaveTextContent(peppyCopy.group_notice_paused);
    expect(container.querySelector("#group-details-google-pointer")).not.toBeNull();
  });

  it("hides the pointer for an MMS group, since Google cannot change a carrier group", () => {
    const { container } = renderDialog({ state: "unlinked" });
    expect(container.querySelector("[data-group-connection]")).toHaveAttribute("data-group-connection", "mms");
    expect(screen.getByText(peppyCopy.group_details_connection_mms)).toBeInTheDocument();
    expect(container.querySelector("#group-details-google-pointer")).toBeNull();
  });

  it("reads a withdrawn group as left, without the self row or the pointer", () => {
    const { container } = renderDialog({ state: "withdrawn" });
    expect(container.querySelector("[data-group-connection]")).toHaveAttribute("data-group-connection", "left");
    expect(screen.getByText(peppyCopy.group_details_connection_left)).toBeInTheDocument();
    expect(container.querySelector("#group-details-google-pointer")).toBeNull();
    expect(container.querySelector("[data-member-self]")).toBeNull();
  });

  it("puts the user first and counts the user in the members heading", () => {
    const { container } = renderDialog({ members: ["+15551230001", "+15551230002"] });
    const items = container.querySelectorAll("#group-members-list > li");
    expect(items[0]).toHaveAttribute("data-member-self", "true");
    expect(items[0]).toHaveTextContent(peppyCopy.group_details_you);
    expect(container.querySelector("#group-members-heading span")).toHaveTextContent("3");
  });

  it("names each member, and shows the number under a resolved contact", () => {
    const { container } = renderDialog({ members: ["+15551230001", "+15551230003"] });
    const alex = container.querySelector("#group-member-\\+15551230001")!;
    expect(alex).toHaveAttribute("data-member-address", "+15551230001");
    expect(within(alex as HTMLElement).getByText("Alex Rivera", { selector: "bdi" })).toBeInTheDocument();
    expect(alex.querySelector("small")).toHaveTextContent(formatPhoneNumber("+15551230001"));
    const unresolved = container.querySelector("#group-member-\\+15551230003")!;
    expect(unresolved.querySelector("small")).toBeNull();
    expect(unresolved.querySelector("bdi")).toHaveTextContent(formatPhoneNumber("+15551230003"));
  });

  it("labels member rows as contact actions, matching sender labels", () => {
    renderDialog({ members: ["+15551230001", "+15551230003"] });
    expect(screen.getByRole("button", { name: "Open Alex Rivera in Contacts" })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: `Add ${formatPhoneNumber("+15551230003")} to contacts` })).toBeInTheDocument();
  });

  it("closes the dialog before opening the member's contact", () => {
    const calls: string[] = [];
    const { container } = renderDialog({
      members: ["+15551230001"],
      onDismiss: () => calls.push("dismiss"),
      onOpenContact: (address) => calls.push(`open ${address}`),
    });
    fireEvent.click(container.querySelector("#group-member-\\+15551230001 button")!);
    expect(calls).toEqual(["dismiss", "open +15551230001"]);
  });

  it("says members are not available yet when the roster is empty", () => {
    const { container } = renderDialog({ members: [] });
    expect(container.querySelector("#group-members-empty")).toHaveTextContent(peppyCopy.group_details_members_empty);
    expect(container.querySelector("#group-members-list")).toBeNull();
  });

  it("keeps a very long name and a long member list inside the dialog", () => {
    const longName = "Extraordinarily long group name ".repeat(6);
    const members = Array.from({ length: 40 }, (_, index) => `+1555${String(1230000 + index).padStart(7, "0")}`);
    const { container } = renderDialog({ name: longName, members });
    expect(container.querySelector("[data-group-fact='name'] dd bdi")).toHaveTextContent(longName.trim());
    expect(container.querySelectorAll("#group-members-list > li")).toHaveLength(41);
  });
});

describe("group name controls", () => {
  const originalShowModal = HTMLDialogElement.prototype.showModal;
  const originalClose = HTMLDialogElement.prototype.close;
  const controls = (overrides: Partial<GroupNameChangeControls> = {}): GroupNameChangeControls => ({
    canChange: true, writesPaused: false, onRequest: vi.fn().mockResolvedValue({ accepted: true, requestId: "rename" }), onDismiss: vi.fn().mockResolvedValue(undefined), ...overrides,
  });
  beforeEach(() => {
    HTMLDialogElement.prototype.showModal = vi.fn(function (this: HTMLDialogElement) { this.open = true; });
    HTMLDialogElement.prototype.close = vi.fn(function (this: HTMLDialogElement) { this.open = false; });
  });
  afterEach(() => {
    cleanup();
    HTMLDialogElement.prototype.showModal = originalShowModal;
    HTMLDialogElement.prototype.close = originalClose;
  });

  it("normalizes a new name and submits it", async () => {
    const nameChange = controls();
    const { container } = renderDialog({ name: "Old", nameChange });
    fireEvent.click(container.querySelector("#group-details-rename-trigger")!);
    const input = screen.getByRole("textbox", { name: peppyCopy.conversation_rename_everyone });
    expect(input).toHaveFocus();
    fireEvent.change(input, { target: { value: "  New  \u200b name  " } });
    fireEvent.submit(container.querySelector("#group-details-rename-form")!);
    await waitFor(() => expect(nameChange.onRequest).toHaveBeenCalledWith("New name"));
    expect(container.querySelector("#group-details-rename-trigger")).toHaveFocus();
  });

  it("validates empty input and avoids unchanged requests", () => {
    const nameChange = controls();
    const { container } = renderDialog({ name: "Old", nameChange });
    fireEvent.click(container.querySelector("#group-details-rename-trigger")!);
    const input = screen.getByRole("textbox", { name: peppyCopy.conversation_rename_everyone });
    fireEvent.change(input, { target: { value: "   " } });
    fireEvent.submit(container.querySelector("#group-details-rename-form")!);
    expect(input).toHaveAttribute("aria-invalid", "true");
    expect(container.querySelector("#group-details-rename-error")).toHaveTextContent(peppyCopy.conversation_rename_everyone_empty_error);
    fireEvent.change(input, { target: { value: " Old " } });
    fireEvent.submit(container.querySelector("#group-details-rename-form")!);
    expect(nameChange.onRequest).not.toHaveBeenCalled();
    expect(container.querySelector("#group-details-rename-trigger")).toHaveFocus();
  });

  it("cancels editing on Escape without dismissing the dialog", () => {
    const { container, onDismiss } = renderDialog({ nameChange: controls() });
    fireEvent.click(container.querySelector("#group-details-rename-trigger")!);
    fireEvent.keyDown(container.querySelector("#group-details-rename-input")!, { key: "Escape" });
    expect(container.querySelector("#group-details-rename-form")).toBeNull();
    expect(container.querySelector("#group-details-rename-trigger")).toHaveFocus();
    expect(onDismiss).not.toHaveBeenCalled();
  });

  it.each(["paused", "needs_phone_update", "offline", "busy"] as const)("explains unavailable state %s", reason => {
    const { container } = renderDialog({ nameChange: controls({ canChange: false, unavailableReason: reason }) });
    const trigger = container.querySelector("#group-details-rename-trigger")!;
    expect(trigger).toHaveAttribute("aria-disabled", "true");
    expect(container.querySelector("#group-name-change-note")).toBeInTheDocument();
    fireEvent.click(trigger);
    expect(container.querySelector("#group-details-rename-form")).toBeNull();
  });

  it("explains paused writes", () => {
    const { container } = renderDialog({ nameChange: controls({ writesPaused: true }) });
    expect(container.querySelector("#group-details-rename-trigger")).toHaveAttribute("aria-disabled", "true");
    expect(container.querySelector("#group-name-change-note")).toBeInTheDocument();
  });

  it.each(["sending", "not_done", "unknown"] as const)("shows %s and dismisses completed changes", state => {
    const nameChange = controls({ activeChange: { requestId: "r1", name: "New", state, reason: "busy" } });
    const { container } = renderDialog({ nameChange });
    expect(container.querySelector(".group-name-change-status")).toHaveAttribute("data-name-change-state", state);
    const dismiss = container.querySelector("#group-name-change-dismiss");
    if (state === "sending") expect(dismiss).toBeNull();
    else {
      fireEvent.click(dismiss!);
      expect(nameChange.onDismiss).toHaveBeenCalledWith("r1");
    }
  });

  it("shows and dismisses a local refusal", async () => {
    const nameChange = controls({ onRequest: vi.fn().mockResolvedValue({ accepted: false, reason: "busy" }) });
    const { container } = renderDialog({ nameChange });
    fireEvent.click(container.querySelector("#group-details-rename-trigger")!);
    fireEvent.change(container.querySelector("#group-details-rename-input")!, { target: { value: "New" } });
    fireEvent.submit(container.querySelector("#group-details-rename-form")!);
    await waitFor(() => expect(container.querySelector("#group-name-change-detail")).toHaveTextContent(peppyCopy.group_member_change_reason_busy));
    fireEvent.click(container.querySelector("#group-name-change-dismiss")!);
    expect(container.querySelector(".group-name-change-status")).toBeNull();
  });

  it("announces a snapshot failure and a confirmed rename without announcing the initial snapshot", () => {
    const props: GroupDetailsDialogProps = { group: { state: "live", name: "Old", members: [] }, contactName, toneSeed: "x", onOpenContact: vi.fn(), onDismiss: vi.fn(), nickname: "Mine", nameChange: controls({ activeChange: { requestId: "r1", name: "New", state: "sending" } }) };
    const { container, rerender } = render(<GroupDetailsDialog {...props} />);
    expect(container.querySelector("#group-name-change-alert")).toBeEmptyDOMElement();
    rerender(<GroupDetailsDialog {...props} nameChange={controls({ activeChange: { requestId: "r1", name: "New", state: "not_done", reason: "busy" } })} />);
    expect(container.querySelector("#group-name-change-alert")).toHaveTextContent(peppyCopy.group_member_change_reason_busy);
    rerender(<GroupDetailsDialog {...props} />);
    rerender(<GroupDetailsDialog {...props} group={{ ...props.group, name: "New" }} nameChange={controls()} />);
    expect(container.querySelector("#group-name-change-status")).toHaveTextContent("Group renamed for everyone. You still see Mine.");
  });

  it("announces a rename once when the next render already shows the new name with no sending change", async () => {
    const onRequest = vi.fn().mockResolvedValue({ accepted: true, requestId: "rename" });
    const props: GroupDetailsDialogProps = { group: { state: "live", name: "Old", members: [] }, contactName, toneSeed: "x", onOpenContact: vi.fn(), onDismiss: vi.fn(), nameChange: controls({ onRequest, pendingRequest: { name: "New" } }) };
    const { container, rerender } = render(<GroupDetailsDialog {...props} />);
    const status = container.querySelector("#group-name-change-status")!;
    const texts: string[] = [];
    const observer = new MutationObserver((records) => {
      for (const record of records) record.addedNodes.forEach((node) => { if (node.textContent) texts.push(node.textContent); });
    });
    observer.observe(status, { childList: true, subtree: true, characterData: true });

    fireEvent.click(container.querySelector("#group-details-rename-trigger")!);
    fireEvent.change(container.querySelector("#group-details-rename-input")!, { target: { value: "New" } });
    fireEvent.submit(container.querySelector("#group-details-rename-form")!);
    await waitFor(() => expect(onRequest).toHaveBeenCalledWith("New"));
    rerender(<GroupDetailsDialog {...props} group={{ ...props.group, name: "New" }} nameChange={controls({ onRequest, pendingRequest: { name: "New" } })} />);
    rerender(<GroupDetailsDialog {...props} group={{ ...props.group, name: "New" }} nameChange={controls({ onRequest, pendingRequest: { name: "New" } })} />);
    await waitFor(() => expect(status).toHaveTextContent("Group renamed for everyone"));
    await new Promise((resolve) => setTimeout(resolve, 0));
    observer.disconnect();

    expect(texts.filter((text) => text.includes("Group renamed for everyone"))).toHaveLength(1);
  });

  it("announces a fast completion once when an older undismissed failure stays visible", async () => {
    const pendingRequest = { name: "New crew", priorRequestId: "old-fail" };
    const oldFailure = { requestId: "old-fail", name: "Old attempt", state: "not_done" as const, reason: "rejected" as const };
    const props: GroupDetailsDialogProps = { group: { state: "live", name: "Weekend crew", members: [] }, contactName, toneSeed: "x", onOpenContact: vi.fn(), onDismiss: vi.fn(), nameChange: controls({ activeChange: oldFailure, pendingRequest }) };
    const { container, rerender } = render(<GroupDetailsDialog {...props} />);
    const status = container.querySelector("#group-name-change-status")!;
    const texts: string[] = [];
    const observer = new MutationObserver((records) => {
      for (const record of records) record.addedNodes.forEach((node) => { if (node.textContent) texts.push(node.textContent); });
    });
    observer.observe(status, { childList: true, subtree: true, characterData: true });

    rerender(<GroupDetailsDialog {...props} group={{ ...props.group, name: "New crew" }} nameChange={controls({ activeChange: oldFailure, pendingRequest })} />);
    rerender(<GroupDetailsDialog {...props} group={{ ...props.group, name: "New crew" }} nameChange={controls({ activeChange: oldFailure, pendingRequest })} />);
    await waitFor(() => expect(status).toHaveTextContent("Group renamed for everyone"));
    await new Promise((resolve) => setTimeout(resolve, 0));
    observer.disconnect();

    expect(container.querySelector("#group-name-change-status")).toHaveTextContent("Group renamed for everyone");
    expect(texts.filter((text) => text.includes("Group renamed for everyone"))).toHaveLength(1);
  });

  it("announces a retry once across an undismissed older failure: sending, then the new name with the old failure still shown", async () => {
    const pendingRequest = { name: "Fresh crew", priorRequestId: "old-fail" };
    const oldFailure = { requestId: "old-fail", name: "Old attempt", state: "not_done" as const, reason: "rejected" as const };
    const sending = { requestId: "retry-1", name: "Fresh crew", state: "sending" as const };
    const props: GroupDetailsDialogProps = { group: { state: "live", name: "Weekend crew", members: [] }, contactName, toneSeed: "x", onOpenContact: vi.fn(), onDismiss: vi.fn(), nameChange: controls({ activeChange: oldFailure, pendingRequest }) };
    const { container, rerender } = render(<GroupDetailsDialog {...props} />);
    const status = container.querySelector("#group-name-change-status")!;
    const texts: string[] = [];
    const observer = new MutationObserver((records) => {
      for (const record of records) record.addedNodes.forEach((node) => { if (node.textContent) texts.push(node.textContent); });
    });
    observer.observe(status, { childList: true, subtree: true, characterData: true });

    rerender(<GroupDetailsDialog {...props} nameChange={controls({ activeChange: sending, pendingRequest })} />);
    await waitFor(() => expect(status).toHaveTextContent(peppyCopy.conversation_rename_started_everyone_announce));
    rerender(<GroupDetailsDialog {...props} group={{ ...props.group, name: "Fresh crew" }} nameChange={controls({ activeChange: oldFailure, pendingRequest })} />);
    await waitFor(() => expect(status).toHaveTextContent("Group renamed for everyone"));
    await new Promise((resolve) => setTimeout(resolve, 0));
    observer.disconnect();

    expect(texts).toContain(peppyCopy.conversation_rename_started_everyone_announce);
    expect(texts.filter((text) => text.includes("Group renamed for everyone"))).toHaveLength(1);
    expect(container.querySelector("#group-name-change-alert")).toBeEmptyDOMElement();
  });

  it("shows the personal name and clears it", async () => {
    const onClearNickname = vi.fn();
    const { container } = renderDialog({ nickname: "Mine", onClearNickname });
    expect(container.querySelector("[data-group-fact='your-name']")).toHaveTextContent("Mine");
    fireEvent.click(container.querySelector("#group-details-use-original-name")!);
    await waitFor(() => expect(onClearNickname).toHaveBeenCalledOnce());
  });

  it("omits the personal row when no nickname exists", () => {
    const { container } = renderDialog({ nameChange: controls() });
    expect(container.querySelector("[data-group-fact='your-name']")).toBeNull();
  });

  const memberControls = (canChange: boolean): GroupMemberChangeControls => ({
    canChange, memberChanges: [], settling: false, writesPaused: false, linkUnhealthy: false, onRequest: vi.fn(), onDismiss: vi.fn(),
  });

  it.each([
    ["members and rename", true, true, undefined],
    ["members only", true, false, peppyCopy.group_details_pointer_rename],
    ["rename only", false, true, peppyCopy.group_details_pointer_members],
    ["neither", false, false, peppyCopy.group_details_google_pointer],
  ] as const)("points to Google Messages for only the missing part: %s", (_label, membersCapable, renameCapable, copy) => {
    const { container } = renderDialog({
      changes: memberControls(membersCapable),
      nameChange: controls(renameCapable ? {} : { canChange: false, unavailableReason: "needs_phone_update" }),
    });
    const pointer = container.querySelector("#group-details-google-pointer");
    if (copy === undefined) expect(pointer).toBeNull();
    else expect(pointer).toHaveTextContent(copy);
  });

  it("keeps the unavailable note screen-reader only when the pointer already gives the update step", () => {
    const { container } = renderDialog({ nameChange: controls({ canChange: false, unavailableReason: "needs_phone_update" }) });
    expect(container.querySelector("#group-details-google-pointer")).toHaveTextContent(peppyCopy.group_details_google_pointer);
    expect(container.querySelector("#group-name-change-note")).toHaveClass("sr-only");
    expect(container.querySelector("#group-details-rename-trigger")).toHaveAttribute("aria-describedby", "group-name-change-note");
  });

  it("treats canChange false without a reason as needing a phone update, so the note stays screen-reader only", () => {
    const { container } = renderDialog({ state: "live", nameChange: controls({ canChange: false }) });
    expect(container.querySelector("#group-details-google-pointer")).toHaveTextContent(peppyCopy.group_details_google_pointer);
    expect(container.querySelector("#group-name-change-note")).toHaveClass("sr-only");
    expect(container.querySelector("#group-name-change-note")).toHaveTextContent(peppyCopy.conversation_rename_unavailable_update);
    expect(container.querySelector("#group-details-rename-trigger")).toHaveAttribute("aria-describedby", "group-name-change-note");
  });

  it("shows a short pending badge with the new name isolated in bdi", () => {
    const nameChange = controls({ activeChange: { requestId: "r1", name: "Team <3 & co", state: "sending" } });
    const { container } = renderDialog({ nameChange });
    expect(container.querySelector("#group-name-change-badge")).toHaveTextContent(peppyCopy.conversation_rename_badge_sending);
    expect(container.querySelector("#group-name-change-detail bdi")).toHaveTextContent("Team <3 & co");
    expect(container.querySelector("#group-name-change-detail")).toHaveTextContent(peppyCopy.conversation_rename_pending.replace("{name}", "Team <3 & co"));
  });

  it.each([
    ["not_done", "busy", peppyCopy.conversation_rename_badge_not_done, peppyCopy.group_member_change_reason_busy],
    ["unknown", undefined, peppyCopy.group_member_change_unknown, peppyCopy.conversation_rename_unknown_everyone],
  ] as const)("shows the short %s badge with its detail", (state, reason, badgeText, detailText) => {
    const { container } = renderDialog({ nameChange: controls({ activeChange: { requestId: "r1", name: "New", state, reason } }) });
    expect(container.querySelector("#group-name-change-badge")).toHaveTextContent(badgeText);
    expect(container.querySelector("#group-name-change-detail")).toHaveTextContent(detailText);
  });

  it("dismisses with OK, described by its badge and detail", async () => {
    const nameChange = controls({ activeChange: { requestId: "r1", name: "New", state: "not_done", reason: "busy" } });
    const { container } = renderDialog({ nameChange });
    const dismiss = container.querySelector("#group-name-change-dismiss")!;
    expect(dismiss).toHaveTextContent(peppyCopy.help_dismiss);
    expect(dismiss).toHaveAttribute("aria-describedby", "group-name-change-badge group-name-change-detail");
    fireEvent.click(dismiss);
    await waitFor(() => expect(nameChange.onDismiss).toHaveBeenCalledWith("r1"));
  });

  it("returns focus to the rename input after dismissing while editing", async () => {
    const nameChange = controls({ activeChange: { requestId: "r1", name: "New", state: "unknown" } });
    const { container } = renderDialog({ name: "Old", nameChange });
    fireEvent.click(container.querySelector("#group-details-rename-trigger")!);
    const input = container.querySelector("#group-details-rename-input") as HTMLElement;
    input.blur();
    fireEvent.click(container.querySelector("#group-name-change-dismiss")!);
    await waitFor(() => expect(input).toHaveFocus());
  });

  it("returns focus to Close after dismissing on a group that cannot rename", async () => {
    const nameChange = controls({ activeChange: { requestId: "r1", name: "New", state: "unknown" } });
    const { container } = renderDialog({ state: "paused", nameChange });
    const dismiss = container.querySelector("#group-name-change-dismiss") as HTMLElement;
    dismiss.focus();
    fireEvent.click(dismiss);
    await waitFor(() => expect(container.querySelector("#group-details-close")).toHaveFocus());
  });

  it("says the group name is for everyone, with the nickname note, and links the hint from the input", () => {
    const { container } = renderDialog({ name: "Old", nickname: "Mine", nameChange: controls() });
    fireEvent.click(container.querySelector("#group-details-rename-trigger")!);
    expect(container.querySelector("#group-details-rename-hint")).toHaveTextContent(peppyCopy.conversation_rename_everyone_hint);
    expect(container.querySelector("#group-details-rename-hint")).toHaveTextContent(fillCopy(peppyCopy.conversation_rename_everyone_nickname_note, { nickname: "Mine" }));
    expect(container.querySelector("#group-details-rename-input")).toHaveAttribute("aria-describedby", "group-details-rename-hint");
  });

  it("keeps the unavailable note visible mid-edit and links it from Save", () => {
    const props = (nameChange: GroupNameChangeControls): GroupDetailsDialogProps => ({ group: { name: "Old", members: [], state: "live" }, contactName, toneSeed: "x", onOpenContact: vi.fn(), onDismiss: vi.fn(), nameChange });
    const { container, rerender } = render(<GroupDetailsDialog {...props(controls())} />);
    fireEvent.click(container.querySelector("#group-details-rename-trigger")!);
    rerender(<GroupDetailsDialog {...props(controls({ canChange: false, unavailableReason: "offline" }))} />);
    expect(container.querySelector("#group-details-rename-form")).not.toBeNull();
    expect(container.querySelector("#group-name-change-note")).toHaveTextContent(peppyCopy.conversation_rename_unavailable_offline);
    expect(container.querySelector("#group-details-rename-save")).toHaveAttribute("aria-describedby", "group-name-change-note");
  });

  it("re-announces a repeated empty-name error with a fresh element", () => {
    const { container } = renderDialog({ name: "Old", nameChange: controls() });
    fireEvent.click(container.querySelector("#group-details-rename-trigger")!);
    fireEvent.change(container.querySelector("#group-details-rename-input")!, { target: { value: "   " } });
    fireEvent.submit(container.querySelector("#group-details-rename-form")!);
    const first = container.querySelector("#group-details-rename-error");
    expect(first).toHaveAttribute("role", "alert");
    fireEvent.submit(container.querySelector("#group-details-rename-form")!);
    expect(container.querySelector("#group-details-rename-error")).toBeInTheDocument();
    expect(container.querySelector("#group-details-rename-error")).not.toBe(first);
  });

  it.each(["escape", "cancel"] as const)("announces that the name was not changed on %s", (way) => {
    const { container } = renderDialog({ name: "Old", nameChange: controls() });
    fireEvent.click(container.querySelector("#group-details-rename-trigger")!);
    if (way === "escape") fireEvent.keyDown(container.querySelector("#group-details-rename-input")!, { key: "Escape" });
    else fireEvent.click(container.querySelector("#group-details-rename-cancel")!);
    expect(container.querySelector("#group-name-change-status")).toHaveTextContent(peppyCopy.conversation_rename_cancelled_everyone_announce);
  });

  it("announces Renaming group once when a rename starts", () => {
    const props = (nameChange: GroupNameChangeControls): GroupDetailsDialogProps => ({ group: { name: "Old", members: [], state: "live" }, contactName, toneSeed: "x", onOpenContact: vi.fn(), onDismiss: vi.fn(), nameChange });
    const { container, rerender } = render(<GroupDetailsDialog {...props(controls())} />);
    rerender(<GroupDetailsDialog {...props(controls({ activeChange: { requestId: "r2", name: "New", state: "sending" } }))} />);
    expect(container.querySelector("#group-name-change-status")).toHaveTextContent(peppyCopy.conversation_rename_started_everyone_announce);
  });

  describe("clearing the personal name", () => {
    it("announces the original name in the status region and returns focus to the rename trigger", async () => {
      const { container } = renderDialog({ name: "Old", nickname: "Mine", onClearNickname: vi.fn().mockResolvedValue(true), nameChange: controls() });
      fireEvent.click(container.querySelector("#group-details-use-original-name")!);
      await waitFor(() => expect(container.querySelector("#group-name-change-status")).toHaveTextContent(peppyCopy.conversation_rename_cleared_announce));
      expect(container.querySelector("#group-details-rename-trigger")).toHaveFocus();
    });

    it("keeps the status region mounted after the nickname unmounts, and moves focus to the name", async () => {
      let finishClear: (cleared: boolean) => void = () => {};
      const onClearNickname = vi.fn(() => new Promise<boolean>(resolve => { finishClear = resolve; }));
      const props: GroupDetailsDialogProps = { group: { name: "Old", members: [], state: "live" }, contactName, toneSeed: "x", onOpenContact: vi.fn(), onDismiss: vi.fn(), nickname: "Mine", onClearNickname };
      const { container, rerender } = render(<GroupDetailsDialog {...props} />);
      fireEvent.click(container.querySelector("#group-details-use-original-name")!);
      rerender(<GroupDetailsDialog {...props} nickname={undefined} />);
      expect(container.querySelector("[data-group-fact='your-name']")).toBeNull();
      finishClear(true);
      await waitFor(() => expect(container.querySelector("#group-name-change-status")).toHaveTextContent(peppyCopy.conversation_rename_cleared_announce));
      expect(container.querySelector("[data-group-fact='name'] dd")).toHaveFocus();
    });

    it("uses aria-disabled while clearing without disabling the control, and ignores repeat activations", async () => {
      let finish: (cleared: boolean) => void = () => {};
      const onClearNickname = vi.fn(() => new Promise<boolean>(resolve => { finish = resolve; }));
      const { container } = renderDialog({ nickname: "Mine", onClearNickname });
      const button = container.querySelector("#group-details-use-original-name")!;
      fireEvent.click(button);
      expect(button).toHaveAttribute("aria-disabled", "true");
      expect(button).not.toBeDisabled();
      fireEvent.click(button);
      expect(onClearNickname).toHaveBeenCalledOnce();
      finish(true);
      await waitFor(() => expect(button).not.toHaveAttribute("aria-disabled"));
    });

    it("announces that the name could not be saved when clearing returns false", async () => {
      const { container } = renderDialog({ nickname: "Mine", onClearNickname: vi.fn().mockResolvedValue(false), nameChange: controls() });
      fireEvent.click(container.querySelector("#group-details-use-original-name")!);
      await waitFor(() => expect(container.querySelector("#group-name-change-alert")).toHaveTextContent(peppyCopy.conversation_rename_failed_local));
    });

    it("shows the failure in the name row and clears it on a successful retry", async () => {
      const onClearNickname = vi.fn().mockResolvedValueOnce(false).mockResolvedValueOnce(true);
      const { container } = renderDialog({ name: "Old", nickname: "Mine", onClearNickname, nameChange: controls() });
      const row = container.querySelector("[data-group-fact='your-name']") as HTMLElement;
      fireEvent.click(container.querySelector("#group-details-use-original-name")!);
      await waitFor(() => expect(row.querySelector("#group-clear-nickname-error")).toHaveTextContent(peppyCopy.conversation_rename_failed_local));
      expect(container.querySelector("#group-name-change-alert")).toHaveTextContent(peppyCopy.conversation_rename_failed_local);
      expect(row.querySelector("#group-clear-nickname-error")).not.toHaveAttribute("role");
      fireEvent.click(container.querySelector("#group-details-use-original-name")!);
      await waitFor(() => expect(container.querySelector("#group-clear-nickname-error")).toBeNull());
      expect(onClearNickname).toHaveBeenCalledTimes(2);
    });

    it("shows the failure when clearing rejects", async () => {
      const onClearNickname = vi.fn().mockRejectedValue(new Error("offline"));
      const { container } = renderDialog({ nickname: "Mine", onClearNickname, nameChange: controls() });
      fireEvent.click(container.querySelector("#group-details-use-original-name")!);
      await waitFor(() => expect(container.querySelector("[data-group-fact='your-name'] #group-clear-nickname-error")).toHaveTextContent(peppyCopy.conversation_rename_failed_local));
    });

    it("keeps the control visible, disabled, and explains why it cannot clear", () => {
      const onClearNickname = vi.fn();
      const { container } = renderDialog({ nickname: "Mine", onClearNickname, clearNicknameUnavailableReason: "Your phone must be online to clear this name." });
      const button = container.querySelector("#group-details-use-original-name")!;
      expect(button).toHaveAttribute("aria-disabled", "true");
      expect(button).toHaveAttribute("aria-describedby", "group-clear-nickname-note");
      expect(container.querySelector("#group-clear-nickname-note")).toHaveTextContent("Your phone must be online to clear this name.");
      fireEvent.click(button);
      expect(onClearNickname).not.toHaveBeenCalled();
    });
  });
});

describe("groupConnection", () => {
  it.each([
    ["proving", "mms"],
  ] as const)("maps %s to %s", (state, connection) => {
    expect(groupConnection(state)).toBe(connection);
  });
});

describe("orderGroupMembers", () => {
  it("orders named contacts A to Z and then unresolved numbers by number", () => {
    const order = orderGroupMembers(
      ["+15551230009", "+15551230003", "+15551230002", "+15551230001"],
      (address) => ({ "+15551230001": "Zed", "+15551230002": "amy" } as Record<string, string>)[address],
    );
    expect(order).toEqual(["+15551230002", "+15551230001", "+15551230003", "+15551230009"]);
  });
});
