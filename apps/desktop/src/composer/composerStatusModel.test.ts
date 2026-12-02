import { describe, expect, it, vi } from "vitest";
import { composerStatusItems } from "./composerStatusModel";

const input = () => ({
  groupLeft: false,
  rcsBlock: { kind: "none" as const },
  groupItems: [],
});

describe("composerStatusItems", () => {
  it("keeps a screen-reader blocker without a visible pause item during the delay", () => {
    const [item] = composerStatusItems({ ...input(), writesPaused: true, showUpdateNotice: false });
    expect(item).toMatchObject({ key: "update-paused", id: "unavailable-hint", srOnly: true });
  });
  it("prioritizes the update pause as the send blocker", () => {
    const items = composerStatusItems({
      ...input(),
      writesPaused: true,
      pendingRecipientReason: "finish adding the recipient",
    });
    expect(items[0]).toMatchObject({
      key: "update-paused",
      id: "unavailable-hint",
      hooks: { "data-send-block": "update" },
    });
    expect(composerStatusItems(input()).some((item) => item.key === "update-paused")).toBe(false);
  });

  it("orders refusals before send blockers and gives the first blocker the unavailable hint id", () => {
    const items = composerStatusItems({
      ...input(),
      pendingRecipientReason: "finish adding the recipient before sending",
      groupItems: [{ key: "group-members-changed", tone: "error", message: "Not sent: group members changed.", actions: [{ id: "resend", label: "Resend", onAction: vi.fn() }] }],
      routeProblem: "choose a phone",
    });

    expect(items.map((item) => item.key)).toEqual(["group-members-changed", "pending-recipient", "route-problem"]);
    expect(items[1]).toMatchObject({ id: "unavailable-hint", message: "Finish adding the recipient before sending." });
  });

  it("uses pending recipient before the group-left send blocker", () => {
    const items = composerStatusItems({
      ...input(),
      pendingRecipientReason: "finish adding the recipient before sending",
      groupLeft: true,
      groupItems: [{ key: "group-left", tone: "warning", message: "You left this group." }],
    });

    expect(items.map((item) => item.key)).toEqual(["pending-recipient", "group-left"]);
    expect(items[0]).toMatchObject({ id: "unavailable-hint", message: "Finish adding the recipient before sending." });
  });

  it("gives a setting-up route blocker its detail, warning tone and block hook, and the unavailable hint id", () => {
    const [item] = composerStatusItems({
      ...input(),
      routeProblem: "Pixel 8 is still setting up. It can send when that finishes.",
      routeProblemKind: "setting-up",
    });

    expect(item).toMatchObject({
      id: "unavailable-hint",
      key: "route-problem",
      tone: "warning",
      message: "Pixel 8 is still setting up. It can send when that finishes.",
      detail: "It is importing your message history, which can take several minutes. Your draft is saved.",
      hooks: { "data-route-block": "setting-up" },
    });
  });

  it("keeps other route problems without the setting-up detail or hook", () => {
    const [item] = composerStatusItems({ ...input(), routeProblem: "choose a phone and SIM" });

    expect(item.detail).toBeUndefined();
    expect(item.hooks).toBeUndefined();
  });

  it("formats main-window reasons after adding the suffix", () => {
    const [item] = composerStatusItems({ ...input(), routeProblem: "choose a phone and SIM", mainWindowRecovery: true });

    expect(item.message).toBe("Choose a phone and SIM in the main window.");
  });

  it("keeps attachment failures screen-reader only and deduplicates matching feedback", () => {
    const [attachment] = composerStatusItems({ ...input(), draftSendBlock: "a file in this draft can't be sent here", draftBlockKind: "attachment" });
    expect(attachment).toMatchObject({ key: "attachment-block", id: "unavailable-hint" });

    const [deduped] = composerStatusItems({ ...input(), routeProblem: "choose a phone", composerFeedback: { key: "draft", message: "Not sent: choose a phone." } });
    expect(deduped).toMatchObject({ srOnly: true, id: "unavailable-hint" });
  });

  it("deduplicates offline feedback whether either reason has a trailing period", () => {
    for (const reason of ["Reconnect to check this draft before sending", "Reconnect to check this draft before sending."]) {
      const [item] = composerStatusItems({ ...input(), draftSendBlock: reason, draftBlockKind: "offline", composerFeedback: { key: "draft", message: "Not sent: Reconnect to check this draft before sending." } });
      expect(item).toMatchObject({ srOnly: true });
    }
  });

  it.each([
    ["choose a phone", "Not sent: choose a phone. "],
    ["choose a phone.", "Not sent:  Choose a phone  "],
    ["choose a phone in the main window", "Not sent: choose a phone."],
    ["choose a phone in the main window.", "Not sent: choose a phone in the main window ."],
  ])("deduplicates reason %j against feedback %j regardless of punctuation or suffix", (reason, message) => {
    const [item] = composerStatusItems({ ...input(), routeProblem: reason, composerFeedback: { key: "draft", message } });
    expect(item).toMatchObject({ srOnly: true });
  });

  it("keeps a distinct notice visible beside feedback for another reason", () => {
    const [item] = composerStatusItems({ ...input(), routeProblem: "choose a phone", composerFeedback: { key: "draft", message: "Not sent: choose a SIM." } });
    expect(item.srOnly).toBeUndefined();
  });

  it("uses the RCS status copy and data hook", () => {
    const [item] = composerStatusItems({ ...input(), rcsBlock: { kind: "link", help: "relink" } });

    expect(item).toMatchObject({ key: "rcs-relink", hooks: { "data-route-block": "link-relink" }, id: "unavailable-hint" });
  });

  it.each(["conflict", "failed-attachment"] as const)("keeps the %s send blocker available to the send button", (draftBlockKind) => {
    const [item] = composerStatusItems({ ...input(), draftSendBlock: "resolve the draft before sending", draftBlockKind });

    expect(item).toMatchObject({ key: draftBlockKind === "conflict" ? "draft-conflict" : "failed-attachment", id: "unavailable-hint", srOnly: true });
  });
});
