import "@testing-library/jest-dom/vitest";
import { conversationWireDefaults } from "./test-support/conversationWireDefaults";
import { resetAppStorage } from "./test-support/appSetup";
import { cleanup, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { formatDateTime } from "@peppy/desktop-ui";
import { App } from "./App";
import { bridge, type DesktopSnapshot, type MessageView } from "./bridge/bridge";
import { peppyCopy } from "./generated/peppyCopy";

const SENT_AT = "1788434460000";
const READ_AT = "1788434520000";

const message = (id: string, overrides: Partial<MessageView> = {}): MessageView => ({
  id,
  revision: id,
  sender: "self",
  body: "Hello",
  timestamp: SENT_AT,
  attachments: [],
  transport: "rcs",
  ...overrides,
});

function snapshot(messages: MessageView[]): DesktopSnapshot {
  return {
    writesPaused: false, version: "1",
    mode: "native",
    connection: { state: "connected", origin: "https://example.test" },
    encryption: { state: "unlocked" },
    gateways: [],
    conversations: [{ ...conversationWireDefaults, id: "aurora", name: "Aurora", preview: "", unread: 0, messages }],
    activeConversationId: "aurora",
    head: { enabled: false, capability: "unsupported" },
    pendingCount: 0,
    quarantineCount: 0,
    notifications: [],
    appFilters: [],
    notificationPreferences: { messageBanners: true, mirroredBanners: true, preview: "full" },
  };
}

function renderMessages(messages: MessageView[]) {
  vi.spyOn(bridge, "load_state").mockImplementation(async () => snapshot(messages));
  render(<App />);
  return async (id: string) => {
    await waitFor(() => expect(document.querySelector(`[data-message-row="${id}"]`)).toBeInTheDocument());
    return document.querySelector<HTMLElement>(`[data-message-meta="${id}"]`);
  };
}

beforeEach(() => {
  vi.restoreAllMocks();
  resetAppStorage();
  vi.spyOn(bridge, "get_app_lock_status").mockResolvedValue({ enabled: false, locked: false, storageAvailable: true, pending: false });
  vi.spyOn(bridge, "subscribe").mockReturnValue(() => undefined);
  vi.spyOn(bridge, "subscribe_lifecycle").mockReturnValue(() => undefined);
  vi.spyOn(bridge, "subscribe_lifecycle_finished").mockReturnValue(() => undefined);
  vi.spyOn(bridge, "set_notification_context").mockResolvedValue();
  vi.spyOn(bridge, "mark_seen").mockResolvedValue();
  vi.spyOn(bridge, "media_page").mockResolvedValue({ items: [] });
});

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

describe("RCS outgoing message states", () => {
  describe("grouped message statuses", () => {
    beforeEach(() => {
      localStorage.setItem("peppy.layout.v1", JSON.stringify({ compactTimestamps: true }));
    });

    it("groups nearby Peppy-sent reads without exposing their ordering times", async () => {
      const meta = renderMessages([
        message("first", { timestamp: "", status: "read", statusAt: undefined, orderedAt: SENT_AT }),
        message("last", { timestamp: "", status: "read", statusAt: undefined, orderedAt: READ_AT }),
      ]);
      expect(await meta("first")).toBeNull();
      const first = document.querySelector('[data-message-row="first"]')!;
      expect(first.querySelector("article")).toHaveAttribute("title", "Read; time unavailable");
      expect(first.querySelector("article")).not.toHaveAttribute("title", formatDateTime(SENT_AT)!);
      expect(first.querySelector("time")).toBeNull();
      expect((await meta("last"))!.querySelector("[data-message-read]")).toHaveTextContent("Read");
      expect(document.querySelector('[data-message-row="last"] time')).toBeNull();
    });

    it("keeps Peppy-sent reads over an hour apart visible", async () => {
      const meta = renderMessages([
        message("first", { timestamp: "", status: "read", statusAt: undefined, orderedAt: SENT_AT }),
        message("last", { timestamp: "", status: "read", statusAt: undefined, orderedAt: "1788438060001" }),
      ]);
      for (const id of ["first", "last"]) {
        expect((await meta(id))!.querySelector("[data-message-read]")).toHaveTextContent("Read");
        expect(document.querySelector(`[data-message-row="${id}"] time`)).toBeNull();
      }
    });

    it("groups reads before a delivery-confirmed message without hiding its status time", async () => {
      const meta = renderMessages([
        message("first", { timestamp: "", status: "read", statusAt: undefined, orderedAt: SENT_AT }),
        message("second", { timestamp: "", status: "read", statusAt: undefined, orderedAt: "1788434490000" }),
        message("third", { timestamp: "", status: "delivery-confirmed", statusAt: READ_AT, orderedAt: READ_AT }),
      ]);
      expect(await meta("first")).toBeNull();
      expect(document.querySelector('[data-message-row="first"] article')).toHaveAttribute("title", "Read; time unavailable");
      expect((await meta("second"))!.querySelector("[data-message-read]")).toHaveTextContent("Read");
      const third = await meta("third");
      expect(third!.querySelector('[aria-label="Delivery confirmed"]')).toBeInTheDocument();
      expect(third!.querySelector("time")).toHaveTextContent(formatDateTime(READ_AT)!);
    });

    it("keeps every Peppy-sent read visible when grouping is disabled", async () => {
      localStorage.setItem("peppy.layout.v1", JSON.stringify({ compactTimestamps: false }));
      const meta = renderMessages([
        message("first", { timestamp: "", status: "read", statusAt: undefined, orderedAt: SENT_AT }),
        message("second", { timestamp: "", status: "read", statusAt: undefined, orderedAt: "1788434490000" }),
        message("third", { timestamp: "", status: "delivery-confirmed", statusAt: READ_AT, orderedAt: READ_AT }),
      ]);
      for (const id of ["first", "second"]) {
        expect((await meta(id))!.querySelector("[data-message-read]")).toHaveTextContent("Read");
      }
      expect((await meta("third"))!.querySelector('[aria-label="Delivery confirmed"]')).toBeInTheDocument();
    });

    it("does not display the ordering time for a single Peppy-sent read", async () => {
      const meta = renderMessages([message("read", { timestamp: "", status: "read", statusAt: undefined, orderedAt: SENT_AT })]);
      const element = await meta("read");
      expect(element!.querySelector("[data-message-read]")).toHaveTextContent("Read");
      expect(element!.querySelector("[data-message-read]")).toHaveAttribute("title", "Read; time unavailable");
      const row = document.querySelector('[data-message-row="read"]')!;
      expect(row.querySelector("time")).toBeNull();
      expect(row).not.toHaveTextContent(formatDateTime(SENT_AT)!);
      expect(row.querySelector("article")).not.toHaveAttribute("title", formatDateTime(SENT_AT)!);
    });

    it("groups consecutive read labels without status times", async () => {
      const meta = renderMessages([
        message("first", { status: "read", statusAt: undefined }),
        message("last", { status: "read", statusAt: undefined, timestamp: READ_AT }),
      ]);
      expect(await meta("first")).toBeNull();
      const bubble = document.querySelector('[data-message-row="first"] article');
      expect(bubble).toHaveAttribute("title", `${formatDateTime(SENT_AT)}, Read; sent time shown because read time is unavailable`);
      expect(bubble!.getAttribute("title")).not.toMatch(/[·✓]/);
      const last = (await meta("last"))!;
      const read = last.querySelector("[data-message-read]")!;
      expect(read).toHaveAttribute("title", "Read; sent time shown because read time is unavailable");
      expect(last.querySelector("time")!.compareDocumentPosition(read) & Node.DOCUMENT_POSITION_FOLLOWING).toBe(Node.DOCUMENT_POSITION_FOLLOWING);
      expect(last.querySelector(".message-meta-separator")).toBeNull();
    });

    it("groups consecutive read labels and status times", async () => {
      const meta = renderMessages([
        message("first", { status: "read", statusAt: READ_AT }),
        message("last", { status: "read", statusAt: READ_AT, timestamp: READ_AT }),
      ]);
      expect(await meta("first")).toBeNull();
      const row = document.querySelector('[data-message-row="first"]')!;
      expect(row.querySelector("time")).toBeNull();
      expect(row.querySelector("[data-message-read]")).toBeNull();
      expect(row.querySelector("article")).toHaveAttribute("title", `${formatDateTime(READ_AT)}, Read`);
      const last = await meta("last");
      expect(last!.querySelector("[data-message-read]")).toHaveTextContent("Read");
      expect(last!.querySelector(".message-meta-separator")).toBeNull();
      expect(last!.querySelector("time")).toHaveTextContent(formatDateTime(READ_AT)!);
      expect(last!.querySelector("[data-message-read]")).toHaveAttribute("title", "Read");
      expect(last!.querySelector(".sr-only")).toBeNull();
      expect(last!.querySelector("time")!.compareDocumentPosition(last!.querySelector("[data-message-read]")!) & Node.DOCUMENT_POSITION_FOLLOWING).toBe(Node.DOCUMENT_POSITION_FOLLOWING);
    });

    it("keeps delivery confirmed when followed by read", async () => {
      const meta = renderMessages([
        message("delivered", { status: "delivery-confirmed", statusAt: SENT_AT }),
        message("read", { status: "read", statusAt: READ_AT, timestamp: READ_AT }),
      ]);
      expect((await meta("delivered"))!.querySelector('[aria-label="Delivery confirmed"]')).toBeInTheDocument();
      expect((await meta("read"))!.querySelector("[data-message-read]")).toHaveTextContent("Read");
    });

    it("keeps attachment failures visible and breaks a delivery status run", async () => {
      const meta = renderMessages([
        message("before", { status: "delivery-confirmed", statusAt: SENT_AT }),
        message("failed", {
          status: "delivery-confirmed",
          timestamp: READ_AT,
          attachments: [{ id: "attachment", name: "file.txt", mediaType: "text/plain", byteSize: 10, state: "ready", rcsSendStatus: "send_failed" }],
        }),
        message("after", { status: "delivery-confirmed", statusAt: READ_AT, timestamp: READ_AT }),
      ]);
      expect((await meta("before"))!.querySelector('[aria-label="Delivery confirmed"]')).toBeInTheDocument();
      const failed = await meta("failed");
      expect(failed).toHaveTextContent("Failed");
      expect(failed!.querySelector('[data-rcs-media-issue-attachment="attachment"]')).toBeInTheDocument();
      expect((await meta("after"))!.querySelector('[aria-label="Delivery confirmed"]')).toBeInTheDocument();
    });

    it("explains a visible fallback time when a later timeless read hides the earlier read status", async () => {
      const meta = renderMessages([
        message("fallback", { status: "read", timestamp: "", statusAt: undefined, orderedAt: SENT_AT, timeFallback: { at: SENT_AT, kind: "delivered" } }),
        message("timeless", { status: "read", timestamp: "", statusAt: undefined, orderedAt: READ_AT }),
      ]);
      const fallback = (await meta("fallback"))!;
      expect(fallback.querySelector("time")).toHaveTextContent(formatDateTime(SENT_AT)!);
      expect(fallback.querySelector("[data-message-read]")).toBeNull();
      const article = document.querySelector('[data-message-row="fallback"] article')!;
      expect(article).toHaveAttribute("title", "Read; delivery time shown because read time is unavailable");
      expect(article.getAttribute("title")).not.toContain("Read; read time unavailable");
      const timeless = (await meta("timeless"))!;
      expect(timeless.querySelector("time")).toBeNull();
      expect(timeless.querySelector("[data-message-read]")).toHaveAttribute("title", "Read; time unavailable");
    });
  });

  it.each([
    ["submitted", "Submitted"],
    ["sent", "Sent"],
    ["delivery-confirmed", "Delivery confirmed"],
  ] as const)("renders %s as its compact status without read or failure wording", async (status, label) => {
    const meta = renderMessages([message("row", { status, statusAt: READ_AT })]);
    const element = await meta("row");
    expect(element).toHaveAttribute("data-status", status);
    expect(element!.querySelector(`[aria-label="${label}"]`)).toBeInTheDocument();
    expect(element).not.toHaveTextContent("Read");
    expect(element!.querySelector("[data-message-read]")).toBeNull();
    expect(element!.querySelector("[data-message-route-hint]")).toBeNull();
  });

  it("does not infer delivery or read from a submitted or sent RCS message", async () => {
    const meta = renderMessages([
      message("submitted", { status: "submitted", statusAt: READ_AT }),
      message("sent", { status: "sent", statusAt: READ_AT }),
    ]);
    for (const id of ["submitted", "sent"]) {
      const element = await meta(id);
      expect(within(element!).queryByText("Read")).toBeNull();
      expect(element!.querySelector("[data-message-read]")).toBeNull();
      expect(element!.querySelector('[aria-label="Delivery confirmed"]')).toBeNull();
    }
  });

  it("renders read after the formatted statusAt time", async () => {
    const meta = renderMessages([message("read", { status: "read", statusAt: READ_AT })]);
    const element = await meta("read");
    expect(element).toHaveAttribute("data-status", "read");
    expect(element!.querySelector('[data-message-read="read"]')).toHaveTextContent("Read");
    expect(element!.querySelector(".message-meta-separator")).toBeNull();
    expect(element!.querySelector("time")).toHaveTextContent(formatDateTime(READ_AT)!);
    expect(element!.querySelector("time")).not.toHaveTextContent(formatDateTime(SENT_AT)!);
    expect(element!.querySelector("[data-message-read]")).toHaveAttribute("title", "Read");
    expect(element!.querySelector(".sr-only")).toBeNull();
    expect(element!.querySelector("time")!.compareDocumentPosition(element!.querySelector("[data-message-read]")!) & Node.DOCUMENT_POSITION_FOLLOWING).toBe(Node.DOCUMENT_POSITION_FOLLOWING);
  });

  it("labels the provider sent time used for read without a valid statusAt", async () => {
    const meta = renderMessages([message("read", { status: "read" })]);
    const element = await meta("read");
    expect(element).toHaveTextContent("Read");
    const read = element!.querySelector("[data-message-read]")!;
    expect(element!.querySelector("time")).toHaveTextContent(formatDateTime(SENT_AT)!);
    expect(element!.querySelector("time")!.compareDocumentPosition(read) & Node.DOCUMENT_POSITION_FOLLOWING).toBe(Node.DOCUMENT_POSITION_FOLLOWING);
    expect(element!.querySelector(".message-meta-separator")).toBeNull();
    expect(read).toHaveAttribute("title", "Read; sent time shown because read time is unavailable");
    expect(read.querySelector(".sr-only")).toHaveTextContent(", sent time shown because read time is unavailable");
  });

  it.each([
    ["sent", "sent time shown because read time is unavailable"],
    ["delivered", "delivery time shown because read time is unavailable"],
    ["received-by-phone", "time received by phone shown because read time is unavailable"],
  ] as const)("labels %s fallback evidence without displaying ordering time", async (kind, clause) => {
    const meta = renderMessages([message("read", { status: "read", timestamp: "", orderedAt: "1788441660000", timeFallback: { at: SENT_AT, kind } })]);
    const element = (await meta("read"))!;
    const read = element.querySelector("[data-message-read]")!;
    expect(element.querySelector("time")).toHaveTextContent(formatDateTime(SENT_AT)!);
    expect(element.querySelector("time")!.compareDocumentPosition(read) & Node.DOCUMENT_POSITION_FOLLOWING).toBe(Node.DOCUMENT_POSITION_FOLLOWING);
    expect(read).toHaveAttribute("title", `Read; ${clause}`);
    expect(read.querySelector(".sr-only")).toHaveTextContent(`, ${clause}`);
    expect(element).not.toHaveTextContent(formatDateTime("1788441660000")!);
  });

  it("keeps fallback reads hours apart separate", async () => {
    localStorage.setItem("peppy.layout.v1", JSON.stringify({ compactTimestamps: true }));
    const meta = renderMessages([
      message("first", { status: "read", timestamp: "", timeFallback: { at: SENT_AT, kind: "sent" } }),
      message("last", { status: "read", timestamp: "", timeFallback: { at: "1788441660000", kind: "sent" } }),
    ]);
    for (const id of ["first", "last"]) {
      const element = (await meta(id))!;
      expect(element.querySelector("time")).toBeInTheDocument();
      expect(element.querySelector("[data-message-read]")).toBeInTheDocument();
    }
  });

  it("consolidates nearby fallback reads and describes the hidden time", async () => {
    localStorage.setItem("peppy.layout.v1", JSON.stringify({ compactTimestamps: true }));
    const meta = renderMessages([
      message("first", { status: "read", timestamp: "", timeFallback: { at: SENT_AT, kind: "sent" } }),
      message("last", { status: "read", timestamp: "", timeFallback: { at: READ_AT, kind: "delivered" } }),
    ]);
    expect(await meta("first")).toBeNull();
    expect(document.querySelector('[data-message-row="first"] article')).toHaveAttribute("title", `${formatDateTime(SENT_AT)}, Read; sent time shown because read time is unavailable`);
    const last = (await meta("last"))!;
    expect(last.querySelector("time")).toHaveTextContent(formatDateTime(READ_AT)!);
    expect(last.querySelector("[data-message-read]")).toHaveAttribute("title", "Read; delivery time shown because read time is unavailable");
  });

  it("does not consolidate real read evidence with a fallback read", async () => {
    localStorage.setItem("peppy.layout.v1", JSON.stringify({ compactTimestamps: true }));
    const meta = renderMessages([
      message("first", { status: "read", timestamp: "", statusAt: SENT_AT }),
      message("last", { status: "read", timestamp: "", timeFallback: { at: READ_AT, kind: "sent" } }),
    ]);
    expect((await meta("first"))!.querySelector("[data-message-read]")).toBeInTheDocument();
    expect((await meta("last"))!.querySelector("[data-message-read]")).toBeInTheDocument();
  });

  it("describes an unavailable read time when a later delivery hides its fallback", async () => {
    localStorage.setItem("peppy.layout.v1", JSON.stringify({ compactTimestamps: true }));
    const meta = renderMessages([
      message("read", { status: "read", timestamp: "", timeFallback: { at: SENT_AT, kind: "sent" } }),
      message("delivered", { status: "delivery-confirmed", timestamp: "", statusAt: READ_AT }),
    ]);
    const read = (await meta("read"))!;
    expect(read.querySelector("time")).toBeNull();
    expect(read.querySelector("[data-message-read]")).toHaveAttribute("title", "Read; read time unavailable");
    expect(read.querySelector(".sr-only")).toHaveTextContent(", read time unavailable");
  });

  it("uses the provider timestamp for a phone-sent message", async () => {
    const meta = renderMessages([message("sent", { status: "sent", statusAt: undefined })]);
    const element = (await meta("sent"))!;
    expect(element.querySelector("time")).toHaveTextContent(formatDateTime(SENT_AT)!);
    expect(element.querySelector('[aria-label="Sent"]')).toHaveAttribute("title", "Sent");
    expect(element).not.toHaveTextContent("Sent");
  });

  it("shows a Google-attributed hint for failed-confirmed only when Google reported it", async () => {
    const meta = renderMessages([message("reported", { status: "failed-confirmed", rcsReported: true })]);
    const element = await meta("reported");
    const hint = element!.querySelector("[data-message-route-hint='reported']");
    expect(hint).toHaveAttribute("data-hint", "failed-reported");
    expect(hint).toHaveTextContent(peppyCopy.rcs_message_failed_reported);
  });

  it("gives a send-state failure the neutral hint instead of the Google-attributed one", async () => {
    const meta = renderMessages([message("fallback", { status: "failed-confirmed", rcsReported: false })]);
    const element = await meta("fallback");
    const hint = element!.querySelector("[data-message-route-hint='fallback']");
    expect(hint).toHaveAttribute("data-hint", "failed");
    expect(hint).toHaveTextContent(peppyCopy.rcs_message_failed_unreported);
    expect(element).not.toHaveTextContent(peppyCopy.rcs_message_failed_reported);
  });

  it("shows the unknown hint inside the meta row with its status", async () => {
    const meta = renderMessages([message("unknown", { status: "unknown" })]);
    const element = await meta("unknown");
    expect(element).toHaveAttribute("data-status", "unknown");
    expect(element!.querySelector("[data-message-route-hint='unknown']")).toHaveAttribute("data-hint", "unknown");
    expect(element!.querySelector("[data-message-route-hint='unknown']")).toHaveTextContent(peppyCopy.rcs_message_unknown_hint);
  });

  it("sets aria-live off on RCS status lines only", async () => {
    localStorage.setItem("peppy.layout.v1", JSON.stringify({ compactTimestamps: false }));
    const meta = renderMessages([
      message("rcs", { status: "sent" }),
      message("sms", { status: "sent", transport: "sms" }),
    ]);
    expect(await meta("rcs")).toHaveAttribute("aria-live", "off");
    expect(await meta("sms")).not.toHaveAttribute("aria-live");
  });

  it("renders no route hint for carrier unknown or failed-confirmed messages", async () => {
    const meta = renderMessages([
      message("sms-unknown", { status: "unknown", transport: "sms" }),
      message("sms-failed", { status: "failed-confirmed", transport: "sms" }),
    ]);
    for (const id of ["sms-unknown", "sms-failed"]) {
      const element = await meta(id);
      expect(element!.querySelector("[data-message-route-hint]")).toBeNull();
      expect(element!.querySelector("[aria-live]")).toBeNull();
    }
  });

  it("uses the read label without a clock icon for a non-RCS read status", async () => {
    const meta = renderMessages([message("sms-read", { status: "read", transport: "sms", statusAt: READ_AT })]);
    const element = await meta("sms-read");
    expect(element).toHaveTextContent("Read");
    expect(element!.querySelector("svg.lucide-clock")).toBeNull();
    expect(element!.querySelector(".message-meta-separator")).toBeInTheDocument();
  });

  it("suppresses the phone-history icon for an RCS self message without status", async () => {
    const meta = renderMessages([
      message("sms-history", { transport: "sms" }),
      message("rcs-history"),
    ]);
    const rcs = await meta("rcs-history");
    expect(rcs).toBeInTheDocument();
    expect(rcs!.querySelector("[data-message-phone-icon]")).toBeNull();
    expect((await meta("sms-history"))!.querySelector("[data-message-phone-icon]")).toBeInTheDocument();
  });

  it("renders an incoming RCS message as an ordinary bubble with no status line", async () => {
    const meta = renderMessages([message("incoming", { sender: "other", senderAddress: "+15550001" })]);
    const element = await meta("incoming");
    expect(element).not.toHaveAttribute("data-status");
    expect(element!.querySelector(".message-meta-status")).toBeNull();
  });

  it("renders nothing for an unknown status string instead of an empty span", async () => {
    const meta = renderMessages([message("mystery", { status: "not-a-status" as MessageView["status"], transport: "sms" })]);
    await waitFor(() => expect(document.querySelector('[data-message-row="mystery"]')).toBeInTheDocument());
    expect(document.querySelector('[data-message-meta="mystery"]')).toBeNull();
    expect(document.querySelectorAll(".message-meta-status:empty")).toHaveLength(0);
  });

  it("keeps the RCS word out of every message row", async () => {
    renderMessages([
      message("a", { status: "read", statusAt: READ_AT }),
      message("b", { status: "failed-confirmed", rcsReported: true }),
      message("c", { status: "unknown" }),
      message("d", { sender: "other" }),
    ]);
    await waitFor(() => expect(document.querySelector('[data-message-row="d"]')).toBeInTheDocument());
    const rows = Array.from(document.querySelectorAll("[data-message-row]"));
    expect(rows.length).toBeGreaterThan(0);
    for (const row of rows) expect(row.textContent).not.toMatch(/\bRCS\b/);
  });
});
