import { describe, expect, it } from "vitest";
import { consolidateBurstMeta, type BurstTimelineEntry, type ConsolidatableStatus } from "./timestamp-bursts";

type Message = {
  id: string;
  timestamp?: string;
  statusAt?: string;
  fallbackTime?: string;
  orderedAt?: string;
  sender?: string;
  shown?: boolean;
  status?: ConsolidatableStatus;
};

const start = "2026-01-01T12:00:00.000Z";
const later = "2026-01-01T12:30:00.000Z";
const boundary: BurstTimelineEntry<Message> = { kind: "boundary" };

function message(id: string, overrides: Partial<Message> = {}): Message {
  return { id, timestamp: start, sender: "self", shown: true, status: "sent", ...overrides };
}

function entry(message: Message): BurstTimelineEntry<Message> {
  return { kind: "message", message };
}

function consolidate(entries: readonly BurstTimelineEntry<Message>[]) {
  return consolidateBurstMeta(entries, {
    id: (item) => item.id,
    senderKey: (item) => item.sender,
    timestamp: (item) => item.timestamp,
    statusAt: (item) => item.statusAt,
    fallbackTime: (item) => item.fallbackTime,
    orderedAt: (item) => item.orderedAt,
    timeShown: (item) => item.shown === true,
    statusKey: (item) => item.status,
  });
}

function result(times: string[] = [], statuses: string[] = [], ends: string[] = []) {
  return { hiddenTimeIds: new Set(times), hiddenStatusIds: new Set(statuses), burstEndIds: new Set(ends) };
}

describe("consolidateBurstMeta", () => {
  it("handles empty entries and singleton messages, including an empty id", () => {
    expect(consolidate([])).toEqual(result());
    expect(consolidate([boundary, boundary])).toEqual(result());
    expect(consolidate([entry(message(""))])).toEqual(result([], [], [""]));
    expect(consolidate([entry(message("")), entry(message("last"))])).toEqual(result([""], [""], ["last"]));
    expect(consolidate([entry(message("")), boundary])).toEqual(result([], [], [""]));
  });

  it.each([
    ["2026-01-01T13:00:00.000Z", true],
    ["2026-01-01T13:00:00.001Z", false],
    ["2026-01-01T11:00:00.000Z", true],
    ["2026-01-01T10:59:59.999Z", false],
  ])("uses absolute adjacent gaps for %s", (timestamp, linked) => {
    expect(consolidate([entry(message("first")), entry(message("second", { timestamp }))]))
      .toEqual(linked ? result(["first"], ["first"], ["second"]) : result([], [], ["first", "second"]));
  });

  it("uses the shared parser for integer epochs, ISO strings, and invalid decimal epochs", () => {
    expect(consolidate([entry(message("epoch", { timestamp: "1767268800000" })), entry(message("iso", { timestamp: later }))]))
      .toEqual(result(["epoch"], ["epoch"], ["iso"]));
    expect(consolidate([entry(message("decimal", { timestamp: "1767268800000.5" })), entry(message("iso", { timestamp: later }))]))
      .toEqual(result([], [], ["decimal", "iso"]));
  });

  it("falls back to statusAt for empty, missing, and invalid timestamps", () => {
    expect(consolidate([
      entry(message("empty", { timestamp: "", statusAt: start })),
      entry(message("missing", { timestamp: undefined, statusAt: later })),
      entry(message("invalid", { timestamp: "invalid", statusAt: later })),
    ])).toEqual(result(["empty", "missing"], ["empty", "missing"], ["invalid"]));
  });

  it("prioritizes a valid timestamp over a distant statusAt", () => {
    expect(consolidate([
      entry(message("first", { statusAt: "2026-01-01T15:00:00.000Z" })),
      entry(message("second", { timestamp: later, statusAt: "2026-01-01T17:00:00.000Z" })),
    ])).toEqual(result(["first"], ["first"], ["second"]));
  });

  it("makes missing or invalid anchors singleton bursts", () => {
    expect(consolidate([
      entry(message("before")),
      entry(message("invalid", { timestamp: "bad", statusAt: "bad" })),
      entry(message("missing", { timestamp: undefined })),
      entry(message("after", { timestamp: later })),
    ])).toEqual(result([], [], ["before", "invalid", "missing", "after"]));
  });

  it("separates senders and treats missing group senders as singleton bursts", () => {
    expect(consolidate([
      entry(message("self")),
      entry(message("other", { sender: "other" })),
      entry(message("group1", { sender: "other:+1" })),
      entry(message("group1-next", { sender: "other:+1" })),
      entry(message("group2", { sender: "other:+2" })),
      entry(message("unknown1", { sender: undefined })),
      entry(message("unknown2", { sender: undefined })),
    ])).toEqual(result(["group1"], ["group1"], ["self", "other", "group1-next", "group2", "unknown1", "unknown2"]));
  });

  it("breaks both runs at explicit boundaries and records the preceding end", () => {
    expect(consolidate([
      boundary, entry(message("first")), entry(message("second")), boundary, boundary,
      entry(message("third")), entry(message("fourth")), boundary,
    ])).toEqual(result(["first", "third"], ["first", "third"], ["second", "fourth"]));
  });

  it.each<ConsolidatableStatus>(["sent", "delivery-confirmed", "read", "read-fallback", "phone-history"])(
    "consolidates consecutive %s statuses", (status) => {
      expect(consolidate([
        entry(message("first", { status })), entry(message("second", { status })), entry(message("third", { status })),
      ])).toEqual(result(["first", "second"], ["first", "second"], ["third"]));
    },
  );

  it.each([
    ["delivery-confirmed", "sent"],
    ["delivery-confirmed", "read"],
    ["sent", undefined],
  ] as const)("breaks status runs on %s to %s", (firstStatus, secondStatus) => {
    expect(consolidate([
      entry(message("first", { status: firstStatus })),
      entry(message("middle", { status: secondStatus })),
      entry(message("last", { status: firstStatus })),
    ])).toEqual(result(["first", "middle"], [], ["last"]));
  });

  it("keeps the last visible timestamp and status on a trailing timeless message", () => {
    expect(consolidate([
      entry(message("visible")),
      entry(message("timeless", { timestamp: later, shown: false, status: undefined })),
    ])).toEqual(result([], [], ["timeless"]));
  });

  it("chains timestamps through a timeless message but breaks status runs", () => {
    expect(consolidate([
      entry(message("first")),
      entry(message("timeless", { timestamp: "2026-01-01T12:50:00.000Z", shown: false, status: undefined })),
      entry(message("last", { timestamp: "2026-01-01T13:40:00.000Z" })),
    ])).toEqual(result(["first"], [], ["last"]));
  });

  it("tracks ends through sender switches, gaps, boundaries, and timeless messages", () => {
    expect(consolidate([
      entry(message("a")), entry(message("b", { shown: false, status: undefined })),
      entry(message("c", { sender: "other" })),
      entry(message("d", { sender: "other", timestamp: "2026-01-01T14:00:00.000Z" })),
      boundary, entry(message("e")), entry(message("f", { shown: false, status: undefined })),
    ])).toEqual(result([], [], ["b", "c", "d", "f"]));
  });

  it("recomputes keepers for history prepend, live append, and status transitions", () => {
    const existing = message("existing", { timestamp: later });
    const history = message("history");
    const appended = message("appended", { timestamp: "2026-01-01T12:45:00.000Z" });
    expect(consolidate([entry(existing)])).toEqual(result([], [], ["existing"]));
    expect(consolidate([entry(history), entry(existing)])).toEqual(result(["history"], ["history"], ["existing"]));
    expect(consolidate([entry(existing), entry(appended)])).toEqual(result(["existing"], ["existing"], ["appended"]));
    expect(consolidate([entry(existing), entry({ ...appended, status: "read" })]))
      .toEqual(result(["existing"], [], ["appended"]));
    expect(consolidate([entry(message("far", { timestamp: "2026-01-01T10:00:00.000Z" })), entry(existing)]))
      .toEqual(result([], [], ["far", "existing"]));
  });
  it("falls back to orderedAt for empty, missing, and invalid timestamps and statusAt", () => {
    expect(consolidate([
      entry(message("empty", { timestamp: "", statusAt: "", orderedAt: start })),
      entry(message("missing", { timestamp: undefined, statusAt: undefined, orderedAt: later })),
      entry(message("invalid", { timestamp: "invalid", statusAt: "bad", orderedAt: later })),
    ])).toEqual(result(["empty", "missing"], ["empty", "missing"], ["invalid"]));
  });

  it("consolidates consecutive read entries anchored only by orderedAt onto the last bubble", () => {
    const readAt = (id: string, orderedAt: string) =>
      entry(message(id, { timestamp: undefined, statusAt: undefined, orderedAt, status: "read", shown: false }));
    expect(consolidate([readAt("a", start), readAt("b", later), readAt("c", later)]))
      .toEqual(result([], ["a", "b"], ["c"]));
  });

  it("prioritizes a valid timestamp over a distant statusAt and orderedAt", () => {
    expect(consolidate([
      entry(message("first")),
      entry(message("second", {
        timestamp: later,
        statusAt: "2026-01-01T17:00:00.000Z",
        orderedAt: "2026-01-01T18:00:00.000Z",
      })),
    ])).toEqual(result(["first"], ["first"], ["second"]));
  });

  it("prioritizes a valid statusAt over a distant orderedAt", () => {
    expect(consolidate([
      entry(message("first", { timestamp: undefined, statusAt: start, orderedAt: "2026-01-01T06:00:00.000Z" })),
      entry(message("second", { timestamp: undefined, statusAt: later, orderedAt: "2026-01-01T18:00:00.000Z" })),
    ])).toEqual(result(["first"], ["first"], ["second"]));
  });

  it.each([
    ["2026-01-01T13:00:00.000Z", true],
    ["2026-01-01T13:00:00.001Z", false],
    ["2026-01-01T11:00:00.000Z", true],
    ["2026-01-01T10:59:59.999Z", false],
  ])("uses absolute orderedAt gaps for %s", (orderedAt, linked) => {
    const anchorless = { timestamp: undefined, statusAt: undefined };
    expect(consolidate([entry(message("first", { ...anchorless, orderedAt: start })), entry(message("second", { ...anchorless, orderedAt }))]))
      .toEqual(linked ? result(["first"], ["first"], ["second"]) : result([], [], ["first", "second"]));
  });

  it("links orderedAt read entries to adjacent timestamp entries within one hour", () => {
    expect(consolidate([
      entry(message("first")),
      entry(message("second", { timestamp: undefined, orderedAt: later, status: "read", shown: false })),
      entry(message("third", { timestamp: undefined, orderedAt: "2026-01-01T13:00:00.000Z", status: "read", shown: false })),
    ])).toEqual(result([], ["second"], ["third"]));
  });

  it("links orderedAt entries to adjacent statusAt entries within one hour", () => {
    expect(consolidate([
      entry(message("statusOnly", { timestamp: undefined, statusAt: start })),
      entry(message("read", { timestamp: undefined, orderedAt: later, status: "read", shown: false })),
    ])).toEqual(result([], [], ["read"]));
  });

  it("splits orderedAt entries beyond one hour from adjacent statusAt entries", () => {
    expect(consolidate([
      entry(message("statusOnly", { timestamp: undefined, statusAt: start })),
      entry(message("read", { timestamp: undefined, orderedAt: "2026-01-01T13:00:00.001Z", status: "read", shown: false })),
    ])).toEqual(result([], [], ["statusOnly", "read"]));
  });

  it("consolidates consecutive read-fallback entries anchored by fallbackTime within one hour only", () => {
    const fallbackAt = (id: string, fallbackTime: string) =>
      entry(message(id, { timestamp: undefined, fallbackTime, status: "read-fallback", shown: false }));
    expect(consolidate([fallbackAt("a", start), fallbackAt("b", later), fallbackAt("c", later)]))
      .toEqual(result([], ["a", "b"], ["c"]));
    expect(consolidate([fallbackAt("a", start), fallbackAt("b", "2026-01-01T13:00:00.001Z")]))
      .toEqual(result([], [], ["a", "b"]));
  });

  it("never collapses read and read-fallback statuses into one keeper", () => {
    expect(consolidate([
      entry(message("real", { status: "read" })),
      entry(message("fallback", { status: "read-fallback" })),
    ])).toEqual(result(["real"], [], ["fallback"]));
    expect(consolidate([
      entry(message("fallback", { status: "read-fallback" })),
      entry(message("real", { status: "read" })),
    ])).toEqual(result(["fallback"], [], ["real"]));
  });

  it("anchors on timestamp > statusAt > fallbackTime > orderedAt", () => {
    expect(consolidate([
      entry(message("first")),
      entry(message("second", {
        timestamp: undefined,
        statusAt: later,
        fallbackTime: "2026-01-01T18:00:00.000Z",
        orderedAt: "2026-01-01T18:00:00.000Z",
      })),
    ])).toEqual(result(["first"], ["first"], ["second"]));
    expect(consolidate([
      entry(message("first")),
      entry(message("second", {
        timestamp: undefined,
        statusAt: undefined,
        fallbackTime: later,
        orderedAt: "2026-01-01T18:00:00.000Z",
      })),
    ])).toEqual(result(["first"], ["first"], ["second"]));
  });

  it("makes entries with no usable timestamp, statusAt, or orderedAt singleton bursts", () => {
    expect(consolidate([
      entry(message("missing", { timestamp: undefined, statusAt: undefined, orderedAt: undefined })),
      entry(message("empty", { timestamp: "", statusAt: "", orderedAt: "" })),
      entry(message("invalid", { timestamp: "bad", statusAt: "bad", orderedAt: "bad" })),
    ])).toEqual(result([], [], ["missing", "empty", "invalid"]));
  });
});
