import { describe, expect, it } from "vitest";
import type { GroupView } from "@peppy/desktop-ui/bridge-contracts";
import { memberChangeNote, memberRows } from "./memberChangeRows";

const ALEX = "+15555550142";
const SAM = "+15555550199";
const NEW = "+15555550177";
type Change = GroupView["memberChanges"][number];

const sending = (member: string, action: "add" | "remove", requestId = `r-${member}`): Change => ({ requestId, action, member, state: "sending" });

describe("member rows", () => {
  it("puts a sending add for a non-member in a pending row, and leaves the roster unchanged", () => {
    const rows = memberRows({ members: [ALEX, SAM], memberChanges: [sending(NEW, "add")] });
    expect(rows).toEqual([
      { member: NEW, pending: true, change: { requestId: "r-" + NEW, action: "add", state: "sending" } },
      { member: ALEX, pending: false, change: undefined },
      { member: SAM, pending: false, change: undefined },
    ]);
  });

  it("puts a change for a roster member on that member's row", () => {
    const rows = memberRows({ members: [ALEX, SAM], memberChanges: [sending(SAM, "remove")] });
    expect(rows.find(row => row.member === SAM)).toMatchObject({ pending: false, change: { action: "remove", state: "sending" } });
  });

  it("shows a settling add as a pending row until the roster has the member", () => {
    const settling = { member: NEW, action: "add" as const };
    expect(memberRows({ members: [ALEX, SAM], memberChanges: [], settling })[0])
      .toMatchObject({ member: NEW, pending: true, change: { state: "settling" } });
    expect(memberRows({ members: [ALEX, SAM, NEW], memberChanges: [], settling }).some(row => row.pending)).toBe(false);
  });

  it("shows a settling removal on the roster row until the member has gone", () => {
    const settling = { member: SAM, action: "remove" as const };
    expect(memberRows({ members: [ALEX, SAM], memberChanges: [], settling }).find(row => row.member === SAM))
      .toMatchObject({ change: { state: "settling" } });
    expect(memberRows({ members: [ALEX], memberChanges: [], settling }).some(row => row.member === SAM)).toBe(false);
  });
});

describe("member change note", () => {
  const gate = { writesPaused: false, linkUnhealthy: false, busy: false, others: 5 };

  it("shows nothing when no reason applies", () => {
    expect(memberChangeNote(gate)).toBeUndefined();
  });

  it("names the first applicable reason in the spec's order", () => {
    expect(memberChangeNote({ ...gate, writesPaused: true, linkUnhealthy: true, busy: true })).toBe("paused");
    expect(memberChangeNote({ ...gate, linkUnhealthy: true, busy: true })).toBe("link");
    expect(memberChangeNote({ ...gate, busy: true })).toBe("wait");
  });

  it("explains a full roster and the minimum roster", () => {
    expect(memberChangeNote({ ...gate, others: 20 })).toBe("full");
    expect(memberChangeNote({ ...gate, others: 2 })).toBe("minimum");
    expect(memberChangeNote({ ...gate, others: 3 })).toBeUndefined();
  });
});
