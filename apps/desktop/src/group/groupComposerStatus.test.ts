import { describe, expect, it, vi } from "vitest";
import { peppyCopy } from "../generated/peppyCopy";
import { groupComposerStatusItems, type GroupComposerStatusInput } from "./groupComposerStatus";

const baseInput = (overrides: Partial<GroupComposerStatusInput> = {}): GroupComposerStatusInput => ({
  creating: false,
  notice: null,
  groupLeft: false,
  displayName: address => address,
  canResend: false,
  checking: false,
  onResend: vi.fn(),
  onReview: vi.fn(),
  onCreateAgain: vi.fn(),
  onStartNewMms: vi.fn(),
  ...overrides,
});

describe("composer actions during a member change hold", () => {
  it("disables Send to updated group, pointing at the updating status", () => {
    const items = groupComposerStatusItems(baseInput({
      notice: { kind: "members-changed", memberRevision: "1" },
      canResend: true,
      memberChangeHold: true,
    }));
    expect(items[0].actions?.find(action => action.id === "group-send-updated"))
      .toMatchObject({ disabled: true, describedBy: "composer-group-member-sending", title: peppyCopy.composer_status_member_change_sending });
  });

  it("disables Create again the same way", () => {
    const items = groupComposerStatusItems(baseInput({
      notice: { kind: "create-unconfirmed" },
      memberChangeHold: true,
    }));
    expect(items[0].actions?.find(action => action.id === "group-create-again"))
      .toMatchObject({ disabled: true, describedBy: "composer-group-member-sending" });
  });

  it("leaves Send to updated group enabled when no change is held", () => {
    const items = groupComposerStatusItems(baseInput({ notice: { kind: "members-changed", memberRevision: "1" }, canResend: true }));
    expect(items[0].actions?.find(action => action.id === "group-send-updated")).toMatchObject({ disabled: false });
  });
});

describe("member change status items", () => {
  it("reports a not_done change as an error alert with a review action in the main window", () => {
    const items = groupComposerStatusItems(baseInput({
      memberChanges: { unsettled: false, failed: [{ member: "+15555550177", action: "add", state: "not_done" }] },
      onReviewMembers: vi.fn(),
    }));
    expect(items.find(item => item.id === "composer-group-member-change")).toMatchObject({
      role: "alert",
      tone: "error",
      message: peppyCopy.composer_status_member_change_failed,
      detailItems: [`${peppyCopy.group_member_change_not_added}: +15555550177`],
      actions: [expect.objectContaining({ id: "group-member-change-review", label: peppyCopy.composer_status_group_review })],
    });
  });

  it("uses the warning tone when any change is unknown, and counts several changes", () => {
    const items = groupComposerStatusItems(baseInput({
      memberChanges: {
        unsettled: false,
        failed: [{ member: "+15555550177", action: "add", state: "not_done" }, { member: "+15555550199", action: "remove", state: "unknown" }],
      },
      onReviewMembers: vi.fn(),
    }));
    expect(items.find(item => item.id === "composer-group-member-change")).toMatchObject({
      tone: "warning",
      message: peppyCopy.composer_status_member_change_failed_many.replace("{count}", "2"),
    });
  });

  it("omits the review action where no review handler is given, as in the composer windows", () => {
    const items = groupComposerStatusItems(baseInput({
      memberChanges: { unsettled: false, failed: [{ member: "+15555550177", action: "add", state: "not_done" }] },
    }));
    expect(items.find(item => item.id === "composer-group-member-change")?.actions ?? []).toEqual([]);
  });

  it("shows an updating status while a change is unsettled, with no action", () => {
    const items = groupComposerStatusItems(baseInput({ memberChanges: { unsettled: true, failed: [] } }));
    expect(items).toEqual([expect.objectContaining({
      id: "composer-group-member-sending",
      role: "status",
      message: peppyCopy.composer_status_member_change_sending,
    })]);
    expect(items[0].actions).toBeUndefined();
  });

  it("shows nothing for member changes when none are unsettled or failed", () => {
    const items = groupComposerStatusItems(baseInput({ memberChanges: { unsettled: false, failed: [] } }));
    expect(items).toEqual([]);
  });
});

it("keeps group resend visible but disabled while updates pause writes", () => {
  const items = groupComposerStatusItems({
    creating: false,
    notice: { kind: "members-changed", memberRevision: "1" },
    groupLeft: false,
    displayName: address => address,
    canResend: true,
    checking: false,
    writesPaused: true,
    onResend: vi.fn(),
    onReview: vi.fn(),
    onCreateAgain: vi.fn(),
    onStartNewMms: vi.fn(),
  });
  expect(items[0].actions?.find(action => action.id === "group-send-updated"))
    .toMatchObject({ disabled: true, describedBy: "update-paused-description" });
});
