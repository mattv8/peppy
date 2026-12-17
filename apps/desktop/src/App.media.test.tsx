import "@testing-library/jest-dom/vitest";
import { conversationWireDefaults } from "./test-support/conversationWireDefaults";
import { resetAppStorage } from "./test-support/appSetup";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { formatDateTime } from "@peppy/desktop-ui";
import { App } from "./App";
import { bridge, type AttachmentView, type DesktopSnapshot, type MediaOpen, type MediaPageItem, type MessageView } from "./bridge/bridge";

const preview = "data:image/gif;base64,R0lGODlhAQABAIAAAAAAAP///ywAAAAAAQABAAACAUwAOw==";

const deferred = <T,>() => {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((done) => { resolve = done; });
  return { promise, resolve };
};

const image = (id: string): AttachmentView => ({
  id,
  name: `${id}.png`,
  mediaType: "image/png",
  byteSize: 1,
  state: "ready",
  previewUrl: preview,
});

const video = (id: string): AttachmentView => ({
  id,
  name: `${id}.mp4`,
  mediaType: "video/mp4",
  byteSize: 1,
  state: "ready",
});

const message = (id: string, attachment: AttachmentView, senderAddress = "+15550001"): MessageView => ({
  id,
  revision: id,
  sender: "other",
  senderAddress,
  body: "",
  timestamp: "1788434460000",
  transport: "mms",
  attachments: [attachment],
});

const pageItem = (attachment: AttachmentView, messageId = `message-${attachment.id}`): MediaPageItem => ({
  attachment,
  messageId,
  timestamp: "1788434460000",
  cursor: { sortAtMs: "1788434460000", localOrder: messageId, messageId, attachmentPosition: 0 },
});
const setMediaPage = (attachment: AttachmentView, messageId: string) =>
  vi.mocked(bridge.media_page).mockResolvedValue({ items: [pageItem(attachment, messageId)] });

const ready = (url: string, attachment: AttachmentView): MediaOpen => ({
  state: "ready",
  url,
  mediaType: attachment.mediaType,
  byteSize: attachment.byteSize,
});

function snapshot(messages: MessageView[], activeConversationId = "aurora"): DesktopSnapshot {
  return {
    writesPaused: false, version: "1",
    mode: "native",
    connection: { state: "connected", origin: "https://example.test" },
    encryption: { state: "unlocked" },
    gateways: [],
    conversations: [
      { ...conversationWireDefaults, id: "aurora", name: "Aurora", preview: "", unread: 0, messages: activeConversationId === "aurora" ? messages : [] },
      { ...conversationWireDefaults, id: "river", name: "River", preview: "", unread: 0, messages: activeConversationId === "river" ? [message("river-message", image("river-image"))] : [] },
    ],
    activeConversationId,
    head: { enabled: false, capability: "unsupported" },
    pendingCount: 0,
    quarantineCount: 0,
    notifications: [],
    appFilters: [],
    notificationPreferences: { messageBanners: true, mirroredBanners: true, preview: "full" },
  };
}

let currentSnapshot: DesktopSnapshot;
let stateHint: (() => void) | undefined;
const setWindowSearch = (search: string) => window.history.replaceState({}, "", search || "/");

beforeEach(() => {
  vi.restoreAllMocks();
  delete bridge.open_media_viewer;
  resetAppStorage();
  currentSnapshot = snapshot([]);
  setWindowSearch("");
  stateHint = undefined;
  vi.spyOn(bridge, "load_state").mockImplementation(async () => currentSnapshot);
  vi.spyOn(bridge, "get_app_lock_status").mockResolvedValue({ enabled: false, locked: false, storageAvailable: true, pending: false });
  vi.spyOn(bridge, "subscribe").mockImplementation((listener) => {
    stateHint = listener;
    return () => undefined;
  });
  vi.spyOn(bridge, "media_page").mockResolvedValue({ items: [] });
  vi.spyOn(bridge, "media_page_around").mockImplementation(async (conversationId, attachmentId, messageId) => {
    const page = await bridge.media_page(conversationId);
    const target = page.items.find(item => item.attachment.id === attachmentId && item.messageId === messageId);
    if (!target) throw new Error("missing media anchor");
    return { target, newer: [], older: [] };
  });
  vi.spyOn(bridge, "media_page_newer").mockResolvedValue({ items: [] });
    vi.spyOn(bridge, "load_media").mockResolvedValue({ state: "pending" });
    vi.spyOn(bridge, "open_media").mockResolvedValue({ state: "pending" });
  vi.spyOn(bridge, "close_media").mockResolvedValue();
  vi.spyOn(bridge, "save_attachment").mockResolvedValue(true);
});

afterEach(() => {
  cleanup();
  delete bridge.open_media_viewer;
  setWindowSearch("");
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

describe("App media wiring", () => {
  it.each([
    ["too-late", "Cancellation was too late.", "error"],
    ["unknown", "Cancellation status is unknown.", "warning"],
    ["failed", "Could not request cancellation.", "error"],
  ] as const)("places %s cancellation notices after the image message", async (state, text, tone) => {
    const first = image("notice-image");
    currentSnapshot = snapshot([{ ...message("notice-message", first), sender: "self", attachments: [first, image("notice-image-2")], sendCancellation: { state: "none", canCancel: true, requiresGatewayUpdate: false } }]);
    const cancel = vi.spyOn(bridge, "cancel_send");
    if (state === "failed") cancel.mockRejectedValueOnce(new Error("offline"));
    else cancel.mockResolvedValueOnce({ state, canCancel: false, requiresGatewayUpdate: false });
    render(<App />);
    fireEvent.click(await screen.findByRole("button", { name: "Cancel send and remove message" }));
    await screen.findByText(text);
    const notice = document.querySelector<HTMLElement>('[data-message-cancellation-notice="notice-message"]')!;
    const frame = document.querySelector('[data-media-frame="notice-message"]')!;
    const article = document.querySelector<HTMLElement>('article[data-media-message-content="notice-message"]')!;
    const group = document.querySelector('[data-message-group="notice-message"]')!;
    const row = document.querySelector('[data-message-row="notice-message"]')!;
    expect(frame.querySelector("[data-media-carousel]")).toBeInTheDocument();
    expect(notice).toHaveAttribute("data-cancellation-tone", tone);
    expect(article).toHaveAttribute("aria-describedby", notice.id);
    expect(notice.parentElement).toBe(group);
    expect(article.compareDocumentPosition(notice) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    expect(notice.nextElementSibling).toBe(row);
  });

  it("renders video-only messages without bubble chrome and places the caption after the video", async () => {
    const attachment = { ...video("clip"), mediaMeta: { width: 1080, height: 1920 } };
    currentSnapshot = snapshot([{ ...message("video-only", attachment), sender: "self", body: "Watch this" }]);

    render(<App />);

    await screen.findByRole("button", { name: "Play video: clip.mp4" });
    const article = document.querySelector<HTMLElement>('article[data-message-id="video-only"]')!;
    const inlineMedia = article.querySelector("[data-inline-media]")!;
    const caption = article.querySelector("[data-message-caption]")!;
    expect(article).toHaveAttribute("data-chromeless");
    expect(article).not.toHaveClass("self");
    expect(article).not.toHaveAttribute("data-peppy-tone");
    expect(article).toHaveStyle("--video-ar: 1080 / 1920");
    expect(caption).toHaveAttribute("data-message-caption", "video-only");
    expect(caption.querySelector(".media-caption-bubble")).toBeInTheDocument();
    expect(caption).toHaveTextContent("Watch this");
    expect(inlineMedia.compareDocumentPosition(caption) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  });

  it.each([
    ["absent", undefined],
    ["zero", { width: 0, height: 1920 }],
    ["NaN", { width: Number.NaN, height: 1920 }],
  ])("does not inline a video aspect ratio when media metadata is %s", async (_state, mediaMeta) => {
    const attachment = { ...video("clip"), mediaMeta };
    currentSnapshot = snapshot([message("video-only", attachment)]);

    render(<App />);

    await screen.findByRole("button", { name: "Play video: clip.mp4" });
    expect(document.querySelector<HTMLElement>('article[data-message-id="video-only"]')?.style.getPropertyValue("--video-ar")).toBe("");
  });

  it("keeps a storage-removed single video chromeless without a caption", async () => {
    const attachment = { ...video("removed-clip"), remoteState: "removed_by_storage_policy" as const, localAvailable: false };
    currentSnapshot = snapshot([message("removed-video", attachment)]);

    render(<App />);

    await waitFor(() => expect(document.querySelector('article[data-message-id="removed-video"]')).toBeInTheDocument());
    const article = document.querySelector<HTMLElement>('article[data-message-id="removed-video"]');
    expect(article).toHaveAttribute("data-chromeless");
    expect(article?.querySelector("[data-message-caption]")).toBeNull();
  });

  it("renders a chromeless subject after its caption", async () => {
    const attachment = video("subject-clip");
    const bidiSubject = "\u202Eevil\u202C subject";
    currentSnapshot = snapshot([{ ...message("subject-video", attachment), body: "Watch this", subject: bidiSubject }]);

    render(<App />);

    await screen.findByRole("button", { name: "Play video: subject-clip.mp4" });
    const article = document.querySelector<HTMLElement>('article[data-message-id="subject-video"]')!;
    const caption = article.querySelector("[data-message-caption]")!;
    const subject = article.querySelector<HTMLElement>(".message-subject")!;
    expect(caption).toContainElement(subject);
    const body = caption.querySelector("p:not(.message-subject)")!;
    expect(body).toHaveTextContent("Watch this");
    expect(body.nextElementSibling).toBe(subject);
    expect(subject.querySelector("bdi")?.textContent).toBe(bidiSubject);
  });

  it("renders a subject-only video caption", async () => {
    currentSnapshot = snapshot([{ ...message("subject-only-video", video("only-subject")), body: "", subject: "Only subject" }]);
    render(<App />);
    await screen.findByRole("button", { name: "Play video: only-subject.mp4" });
    const caption = document.querySelector('[data-message-caption="subject-only-video"]')!;
    expect(caption).toHaveTextContent("Subject: Only subject");
    expect(caption.querySelectorAll("p")).toHaveLength(1);
  });

  it("keeps mixed attachment messages in their bubble", async () => {
    const clip = video("mixed-clip");
    currentSnapshot = snapshot([{ ...message("mixed", clip), attachments: [clip, image("mixed-file")] }]);

    render(<App />);

    await screen.findByRole("button", { name: "Play video: mixed-clip.mp4" });
    const article = document.querySelector<HTMLElement>('article[data-message-id="mixed"]')!;
    expect(article).not.toHaveAttribute("data-chromeless");
    expect(article).toHaveClass("other");
    expect(article).toHaveAttribute("data-peppy-tone");
  });

  it("leaves text-only self bubbles unchanged", async () => {
    currentSnapshot = snapshot([{ ...message("text-only", image("unused")), sender: "self", body: "Still a bubble", transport: "sms", attachments: [] }]);

    render(<App />);

    await screen.findByText("Still a bubble");
    const article = document.querySelector<HTMLElement>('article[data-message-id="text-only"]')!;
    expect(article).toHaveClass("self");
    expect(article).not.toHaveAttribute("data-chromeless");
    expect(article).not.toHaveAttribute("data-peppy-tone");
  });

  it("opens composer media in a native viewer when the bridge supports it", async () => {
    const attachment = image("composer-image");
    currentSnapshot = snapshot([message("composer-message", attachment)]);
    setMediaPage(attachment, "composer-message");
    setWindowSearch("?window=composer&conversationId=aurora");
    const openMediaViewer = vi.fn().mockResolvedValue(undefined);
    Object.assign(bridge, { open_media_viewer: openMediaViewer });

    render(<App />);
    fireEvent.click(await screen.findByRole("button", { name: "composer-image.png" }));

    await waitFor(() => expect(openMediaViewer).toHaveBeenCalledWith("aurora", "composer-image", "composer-message"));
    expect(screen.queryByRole("dialog", { name: "Media viewer" })).not.toBeInTheDocument();
  });

  it("keeps the main-window media modal when native viewer support exists", async () => {
    const attachment = image("main-image");
    currentSnapshot = snapshot([message("main-message", attachment)]);
    setMediaPage(attachment, "main-message");
    const openMediaViewer = vi.fn().mockResolvedValue(undefined);
    Object.assign(bridge, { open_media_viewer: openMediaViewer });

    render(<App />);
    fireEvent.click(await screen.findByRole("button", { name: "main-image.png" }));

    await screen.findByRole("dialog", { name: "Media viewer" });
    expect(openMediaViewer).not.toHaveBeenCalled();
  });

  it("falls back to the composer media modal when the native viewer is unavailable", async () => {
    const attachment = image("fallback-image");
    currentSnapshot = snapshot([message("fallback-message", attachment)]);
    setMediaPage(attachment, "fallback-message");
    setWindowSearch("?window=composer&conversationId=aurora");

    render(<App />);
    fireEvent.click(await screen.findByRole("button", { name: "fallback-image.png" }));

    await screen.findByRole("dialog", { name: "Media viewer" });
  });

  it("renders consecutive MMS image runs with per-message metadata and opens the clicked image once", async () => {
    const first = message("first", image("first-image"));
    const second = message("second", image("second-image"));
    const third = message("third", image("third-image"), "+15550002");
    currentSnapshot = snapshot([first, second, third]);
    vi.mocked(bridge.media_page).mockResolvedValue({ items: [pageItem(first.attachments[0], first.id), pageItem(second.attachments[0], second.id), pageItem(third.attachments[0], third.id)] });
    vi.mocked(bridge.load_media).mockResolvedValue(ready("blob:first", first.attachments[0]));

    render(<App />);

    await screen.findByRole("button", { name: "Photo, 1 of 2" });
    expect(document.querySelectorAll("[data-media-message-grid]")).toHaveLength(2);
    expect(document.querySelector('[data-message-meta="first"]')).toBeInTheDocument();
    expect(document.querySelector('[data-message-meta="second"]')).toBeInTheDocument();
    expect(document.querySelector('[data-message-meta="third"]')).toBeInTheDocument();
    expect(document.querySelector('[data-message-row="first"]')?.closest("[data-sender]"))
      .not.toBe(document.querySelector('[data-message-row="third"]')?.closest("[data-sender]"));

    fireEvent.click(screen.getByRole("button", { name: "Photo, 1 of 2" }));
    expect(await screen.findByRole("dialog", { name: "Media viewer" })).toBeInTheDocument();
    expect(bridge.load_media).toHaveBeenCalledTimes(1);
    expect(bridge.load_media).toHaveBeenCalledWith("first-image");
  });

  it("puts hidden timestamps on their media hover surfaces while retaining the burst keeper metadata", async () => {
    const first = message("first", image("first-image"));
    const second = message("second", image("second-image"));
    currentSnapshot = snapshot([first, second]);

    render(<App />);

    await screen.findByRole("button", { name: "Photo, 1 of 2" });
    const slides = document.querySelectorAll<HTMLElement>("[data-media-slide]");
    expect(slides[0]).toHaveAttribute("title", formatDateTime(first.timestamp)!);
    expect(slides[1]).not.toHaveAttribute("title");
    expect(document.querySelector('[data-message-meta="first"] time')).not.toBeInTheDocument();
    expect(document.querySelector('[data-message-meta="second"] time')).toHaveTextContent(formatDateTime(second.timestamp)!);
  });

  it("groups a Peppy-sent image and text read without exposing ordering times", async () => {
    const sentImage = { ...image("sent-image"), rcsSendStatus: "sent" as const };
    currentSnapshot = snapshot([
      { ...message("image", sentImage), sender: "self", transport: "rcs", timestamp: "", status: "read", statusAt: undefined, orderedAt: "1788434460000" },
      { ...message("text", sentImage), sender: "self", transport: "rcs", body: "I need to...", attachments: [], timestamp: "", status: "read", statusAt: undefined, orderedAt: "1788434490000" },
      { ...message("delivered", sentImage), sender: "self", transport: "rcs", body: "Delivered", attachments: [], timestamp: "", status: "delivery-confirmed", statusAt: "1788434520000", orderedAt: "1788434520000" },
    ]);
    render(<App />);
    await screen.findByText("I need to...");

    const imageRow = document.querySelector('[data-message-row="image"]')!;
    expect(imageRow.querySelector("[data-message-read]")).toBeNull();
    expect(imageRow.querySelector("time")).toBeNull();
    const imageArticle = document.querySelector('article[data-media-message-content="image"]');
    expect(imageArticle).toHaveAttribute("title", "Read; time unavailable");
    expect(imageArticle).not.toHaveAttribute("title", formatDateTime("1788434460000")!);
    const textRow = document.querySelector('[data-message-row="text"]')!;
    expect(textRow.querySelector("[data-message-read]")).toHaveTextContent("Read");
    expect(textRow.querySelector("time")).toBeNull();
    const delivered = document.querySelector('[data-message-row="delivered"]')!;
    expect(delivered.querySelector("time")).toHaveTextContent(formatDateTime("1788434520000")!);
    expect(delivered.querySelector('[aria-label="Delivery confirmed"]')).toBeInTheDocument();
  });

  it("consolidates fallback read times across image and text rows", async () => {
    const sentImage = { ...image("sent-image"), rcsSendStatus: "sent" as const };
    currentSnapshot = snapshot([
      { ...message("image", sentImage), sender: "self", transport: "rcs", timestamp: "", status: "read", timeFallback: { at: "1788434460000", kind: "received-by-phone" } },
      { ...message("text", sentImage), sender: "self", transport: "rcs", body: "Fallback text", attachments: [], timestamp: "", status: "read", timeFallback: { at: "1788434490000", kind: "delivered" } },
    ]);
    render(<App />);
    await screen.findByText("Fallback text");
    const imageRow = document.querySelector('[data-message-row="image"]')!;
    expect(imageRow.querySelector("time")).toBeNull();
    expect(imageRow.querySelector("[data-message-read]")).toBeNull();
    expect(document.querySelector('article[data-media-message-content="image"]')).toHaveAttribute("title", `${formatDateTime("1788434460000")}, Read; time received by phone shown because read time is unavailable`);
    const textRow = document.querySelector('[data-message-row="text"]')!;
    const read = textRow.querySelector("[data-message-read]")!;
    expect(read).toHaveAttribute("title", "Read; delivery time shown because read time is unavailable");
    expect(textRow.querySelector("time")!.compareDocumentPosition(read) & Node.DOCUMENT_POSITION_FOLLOWING).toBe(Node.DOCUMENT_POSITION_FOLLOWING);
  });

  it("consolidates matching outgoing media statuses and timestamps onto the final slide", async () => {
    const first = { ...message("first", image("first-image")), sender: "self" as const, status: "delivery-confirmed" as const, statusAt: "1788434460000" };
    const second = { ...message("second", image("second-image")), sender: "self" as const, status: "delivery-confirmed" as const, timestamp: "1788434520000", statusAt: "1788434520000" };
    currentSnapshot = snapshot([first, second]);

    render(<App />);

    await screen.findByRole("button", { name: "Photo, 1 of 2" });
    const slides = document.querySelectorAll<HTMLElement>("[data-media-slide]");
    const firstMeta = document.querySelector<HTMLElement>('[data-message-meta="first"]')!;
    const secondMeta = document.querySelector<HTMLElement>('[data-message-meta="second"]')!;
    expect(firstMeta.querySelector("time")).not.toBeInTheDocument();
    expect(within(firstMeta).queryByRole("img", { name: "Delivery confirmed" })).not.toBeInTheDocument();
    expect(slides[0]).toHaveAttribute("title", `${formatDateTime(first.statusAt)}, Delivery confirmed`);
    expect(secondMeta.querySelector("time")).toHaveTextContent(formatDateTime(second.statusAt)!);
    expect(within(secondMeta).getByRole("img", { name: "Delivery confirmed" })).toBeInTheDocument();
    expect(slides[1]).not.toHaveAttribute("title");
  });

  it("retains different outgoing media statuses while consolidating timestamps", async () => {
    const first = { ...message("first", image("first-image")), sender: "self" as const, status: "delivery-confirmed" as const, statusAt: "1788434460000" };
    const second = { ...message("second", image("second-image")), sender: "self" as const, status: "sent" as const, timestamp: "1788434520000", statusAt: "1788434520000" };
    currentSnapshot = snapshot([first, second]);

    render(<App />);

    await screen.findByRole("button", { name: "Photo, 1 of 2" });
    const slides = document.querySelectorAll<HTMLElement>("[data-media-slide]");
    const firstMeta = document.querySelector<HTMLElement>('[data-message-meta="first"]')!;
    const secondMeta = document.querySelector<HTMLElement>('[data-message-meta="second"]')!;
    expect(firstMeta.querySelector("time")).not.toBeInTheDocument();
    expect(within(firstMeta).getByRole("img", { name: "Delivery confirmed" })).toBeInTheDocument();
    expect(slides[0]).toHaveAttribute("title", formatDateTime(first.statusAt)!);
    expect(secondMeta.querySelector("time")).toHaveTextContent(formatDateTime(second.statusAt)!);
    expect(within(secondMeta).getByRole("img", { name: "Sent" })).toBeInTheDocument();
    expect(slides[1]).not.toHaveAttribute("title");
  });

  it("preserves captions and renders a v3 ready thumbnail while its original is remote", async () => {
    const thumbnail = image("remote-thumbnail");
    const original = { ...image("remote-original"), state: "pending" as const, previewUrl: undefined, transfer: "download" as const, mediaMeta: { thumbnail } };
    const captioned = { ...message("captioned", original), body: "A retained caption" };
    currentSnapshot = snapshot([captioned, message("following", image("following-image"))]);
    vi.mocked(bridge.media_page).mockResolvedValue({
      items: [{ ...pageItem(original, captioned.id), mediaMeta: { thumbnail } }],
    });

    render(<App />);

    expect(await screen.findByText("A retained caption")).toBeInTheDocument();
    expect(document.querySelectorAll('[data-message-row="captioned"]')).toHaveLength(1);
    expect(screen.getByRole("button", { name: "remote-original.png" })).toHaveAttribute("data-attachment-id", "remote-original");
    fireEvent.click(screen.getByRole("tab", { name: "Media" }));
    const cell = await screen.findByRole("button", { name: "remote-original.png" });
    expect(cell.closest("[data-media-tile]")).toHaveAttribute("data-state", "ready");
    expect(cell.querySelector("img")).toHaveAttribute("src", preview);
  });

  it("uses gallery hover actions to create a public link", async () => {
    const attachment = image("shared-image");
    currentSnapshot = snapshot([message("shared-message", attachment)]);
    vi.mocked(bridge.media_page).mockResolvedValue({ items: [pageItem(attachment, "shared-message")] });
    vi.spyOn(bridge, "publish_attachment").mockResolvedValue({ url: "https://example.test/public", expiresInSeconds: 3600 });
    render(<App />);
    await screen.findByRole("button", { name: "shared-image.png" });
    expect(bridge.publish_attachment).not.toHaveBeenCalled();
    expect(screen.queryByText("Attachment actions")).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Create public link" }));
    await waitFor(() => expect(screen.getByRole("button", { name: "Copy public link" })).toBeInTheDocument());
    expect(bridge.publish_attachment).toHaveBeenCalledWith("shared-image");
  });

  it("opens an exact old target from one anchor query and pages both directions", async () => {
    const newest = image("newest");
    const middle = image("reused");
    const reusedElsewhere = image("reused");
    const oldest = image("oldest");
    const oldCursor = { sortAtMs: "2", localOrder: "2", messageId: "middle-message", attachmentPosition: 0 };
    const newCursor = { sortAtMs: "3", localOrder: "3", messageId: "middle-message", attachmentPosition: 0 };
    currentSnapshot = snapshot([
      message("newest-message", newest),
      message("middle-message", middle),
      message("reused-elsewhere-message", reusedElsewhere, "+15550002"),
      message("oldest-message", oldest),
    ]);
    vi.mocked(bridge.media_page_around).mockResolvedValue({ target: pageItem(middle, "middle-message"), newer: [], older: [], newerCursor: newCursor, olderCursor: oldCursor });
    vi.mocked(bridge.media_page_newer).mockResolvedValue({ items: [pageItem(newest, "newest-message")] });
    vi.mocked(bridge.media_page).mockResolvedValue({ items: [pageItem(oldest, "oldest-message")] });
    vi.mocked(bridge.load_media).mockResolvedValue(ready("blob:image", oldest));

    render(<App />);
    fireEvent.click(await screen.findByRole("button", { name: "Photo, 2 of 2" }));
    await screen.findByRole("dialog", { name: "Media viewer" });
    expect(bridge.media_page_around).toHaveBeenCalledWith("aurora", "reused", "middle-message", 40);
    expect(bridge.media_page).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole("button", { name: "Newer image" }));
    await screen.findByRole("img", { name: "newest.png" });
    fireEvent.click(screen.getByRole("button", { name: "Older image" }));
    await waitFor(() => expect(document.getElementById("lightbox-position-label")).toHaveTextContent("Image 2 of at least 2 loaded"));
    fireEvent.click(screen.getByRole("button", { name: "Older image" }));
    await screen.findByRole("img", { name: "oldest.png" });
    expect(bridge.media_page_newer).toHaveBeenCalledWith("aurora", newCursor, 40);
    expect(bridge.media_page).toHaveBeenCalledWith("aurora", oldCursor, 40);
    expect(document.getElementById("lightbox-position-label")).toHaveTextContent("Image 3 of 3");
  });

  it("fences delayed gallery and original responses after a selection change or close", async () => {
    const page = deferred<Awaited<ReturnType<typeof bridge.media_page_around>>>();
    const original = deferred<MediaOpen>();
    const attachment = image("fenced-image");
    currentSnapshot = snapshot([message("fenced-message", attachment)]);
    vi.mocked(bridge.media_page_around).mockReturnValue(page.promise);

    render(<App />);
    fireEvent.click(await screen.findByRole("button", { name: "fenced-image.png" }));
    fireEvent.click(screen.getByText("River"));
    currentSnapshot = snapshot([], "river");
    await act(async () => stateHint?.());
    await act(async () => page.resolve({ target: pageItem(attachment, "fenced-message"), newer: [], older: [] }));
    expect(screen.queryByRole("dialog", { name: "Media viewer" })).not.toBeInTheDocument();

    currentSnapshot = snapshot([message("fenced-message", attachment)]);
    await act(async () => stateHint?.());
    vi.mocked(bridge.media_page_around).mockResolvedValue({ target: pageItem(attachment, "fenced-message"), newer: [], older: [] });
    vi.mocked(bridge.load_media).mockReturnValue(original.promise);
    fireEvent.click(await screen.findByText("Aurora"));
    fireEvent.click(await screen.findByRole("button", { name: "fenced-image.png" }));
    await screen.findByRole("dialog", { name: "Media viewer" });
    fireEvent.click(screen.getByRole("button", { name: "Close media viewer" }));
    await act(async () => original.resolve(ready("blob:old", attachment)));
    await waitFor(() => expect(bridge.close_media).toHaveBeenCalledWith("fenced-image", "blob:old"));
    expect(bridge.close_media).toHaveBeenCalledTimes(1);
  });

  it("retries a pending original after one bridge state hint without a further click", async () => {
    const attachment = image("pending-image");
    currentSnapshot = snapshot([message("pending-message", attachment)]);
    vi.mocked(bridge.media_page).mockResolvedValue({ items: [pageItem(attachment, "pending-message")] });
    vi.mocked(bridge.load_media)
      .mockResolvedValueOnce({ state: "pending" });
    vi.mocked(bridge.open_media).mockResolvedValueOnce(ready("blob:ready", attachment));

    render(<App />);
    fireEvent.click(await screen.findByRole("button", { name: "pending-image.png" }));
    expect(await screen.findByText("Downloading from phone…")).toBeInTheDocument();
    await act(async () => stateHint?.());
    expect(await screen.findByRole("img", { name: "pending-image.png" })).toHaveAttribute("src", "blob:ready");
    expect(bridge.load_media).toHaveBeenCalledTimes(1);
    expect(bridge.open_media).toHaveBeenCalledTimes(1);
  });

  it.each(["native", "browser"] as const)("renders body and caption links for the %s host while keeping subjects plain", async (hostKind) => {
    const bodyUrl = "https://example.test/body";
    const captionUrl = "https://example.test/caption";
    const subjectUrl = "https://example.test/subject";
    const bodyMessage = { ...message("linked-body", image("unused-body-image")), body: `Open ${bodyUrl}`, transport: "sms" as const, attachments: [] };
    const captionMessage = { ...message("linked-caption", image("linked-image")), body: `Caption ${captionUrl}`, subject: `Reference ${subjectUrl}` };
    currentSnapshot = snapshot([bodyMessage, captionMessage]);
    const openExternal = vi.spyOn(bridge as { open_external_url(url: string): Promise<void> }, "open_external_url").mockResolvedValue();

    render(<App hostKind={hostKind} />);

    const bodyLink = await screen.findByRole("link", { name: bodyUrl });
    const captionLink = screen.getByRole("link", { name: captionUrl });
    expect(bodyLink).toHaveAttribute("href", bodyUrl);
    expect(captionLink).toHaveAttribute("href", captionUrl);
    const subject = document.querySelector('[data-message-caption="linked-caption"] .message-subject')!;
    expect(subject).toHaveTextContent(`Subject: Reference ${subjectUrl}`);
    expect(subject.querySelector("a")).toBeNull();
    if (hostKind === "native") {
      fireEvent.click(bodyLink);
      fireEvent.click(captionLink);
      expect(openExternal).toHaveBeenNthCalledWith(1, bodyUrl);
      expect(openExternal).toHaveBeenNthCalledWith(2, captionUrl);
    } else {
      expect(bodyLink).toHaveAttribute("target", "_blank");
      expect(captionLink).toHaveAttribute("target", "_blank");
      expect(openExternal).not.toHaveBeenCalled();
    }
  });

});

describe("inline preview retention across refreshes", () => {
  const withPreview = (attachment: AttachmentView, previewUrl: string | undefined): AttachmentView => ({ ...attachment, previewUrl });
  const thumbnailOf = (id: string, previewUrl?: string): AttachmentView => withPreview(image(id), previewUrl);
  const pendingOriginal = (id: string, thumbnail: AttachmentView): AttachmentView => ({
    ...image(id),
    state: "pending",
    previewUrl: undefined,
    transfer: "download",
    mediaMeta: { thumbnail },
  });
  const refreshed = (messages: MessageView[]): DesktopSnapshot => {
    const marked = messages.map((item) => ({ ...item, body: "refreshed" }));
    return snapshot(marked);
  };
  const refresh = async (messages: MessageView[]) => {
    currentSnapshot = refreshed(messages);
    await act(async () => stateHint?.());
    await screen.findAllByText("refreshed");
  };
  const imageSource = (attachmentId: string) => document.querySelector(`[data-attachment-id="${attachmentId}"] img`)?.getAttribute("src") ?? null;

  it("keeps a ready nested thumbnail preview when a refresh omits its URL", async () => {
    const original = pendingOriginal("orig-1", thumbnailOf("thumb-1", "blob:thumb-1"));
    currentSnapshot = snapshot([message("m1", original)]);
    render(<App />);
    await waitFor(() => expect(imageSource("orig-1")).toBe("blob:thumb-1"));

    await refresh([message("m1", pendingOriginal("orig-1", thumbnailOf("thumb-1")))]);

    expect(imageSource("orig-1")).toBe("blob:thumb-1");
  });

  it("drops a nested thumbnail preview when the refresh replaces the thumbnail", async () => {
    currentSnapshot = snapshot([message("m1", pendingOriginal("orig-1", thumbnailOf("thumb-1", "blob:thumb-1")))]);
    render(<App />);
    await waitFor(() => expect(imageSource("orig-1")).toBe("blob:thumb-1"));

    await refresh([message("m1", pendingOriginal("orig-1", thumbnailOf("thumb-2")))]);

    expect(imageSource("orig-1")).toBeNull();
  });

  it("prefers a newer refreshed nested URL over the retained one", async () => {
    currentSnapshot = snapshot([message("m1", pendingOriginal("orig-1", thumbnailOf("thumb-1", "blob:thumb-old")))]);
    render(<App />);
    await waitFor(() => expect(imageSource("orig-1")).toBe("blob:thumb-old"));

    await refresh([message("m1", pendingOriginal("orig-1", thumbnailOf("thumb-1", "blob:thumb-new")))]);

    expect(imageSource("orig-1")).toBe("blob:thumb-new");
  });

  it("does not keep a top-level preview once the attachment is no longer ready", async () => {
    const ready = image("ready-1");
    currentSnapshot = snapshot([message("m1", ready)]);
    render(<App />);
    await waitFor(() => expect(imageSource("ready-1")).toBe(preview));

    await refresh([message("m1", { ...ready, state: "pending", previewUrl: undefined, transfer: "download" })]);

    expect(imageSource("ready-1")).toBeNull();
  });

  it("renders a ready top-level original as the fallback when the thumbnail is pending, and keeps it across refresh", async () => {
    const pendingThumbnail: AttachmentView = { ...thumbnailOf("thumb-2"), state: "pending" };
    const original = { ...withPreview(image("orig-2"), "blob:original"), mediaMeta: { thumbnail: pendingThumbnail } };
    currentSnapshot = snapshot([message("m1", original)]);
    render(<App />);
    await waitFor(() => expect(imageSource("orig-2")).toBe("blob:original"));

    await refresh([message("m1", { ...original, previewUrl: undefined })]);

    expect(imageSource("orig-2")).toBe("blob:original");
  });

  it("keeps an uploading attachment's immutable preview when it becomes ready", async () => {
    const uploading = { ...withPreview(image("upload-1"), "blob:upload"), state: "uploading" as const };
    currentSnapshot = snapshot([{ ...message("m1", uploading), transport: "sms" as const }]);
    render(<App />);
    await waitFor(() => expect(imageSource("upload-1")).toBe("blob:upload"));

    await refresh([{ ...message("m1", withPreview(image("upload-1"), undefined)), transport: "sms" as const }]);

    expect(imageSource("upload-1")).toBe("blob:upload");
  });

  it("scopes a retained preview to the message that held it when attachment ids repeat", async () => {
    const first = message("m1", withPreview(image("shared"), "blob:first"));
    const second = message("m2", withPreview(image("shared"), "blob:second"));
    currentSnapshot = snapshot([first, second]);
    render(<App />);
    await waitFor(() => expect(document.querySelector('img[src="blob:first"]')).toBeInTheDocument());
    expect(document.querySelector('img[src="blob:second"]')).toBeInTheDocument();

    await refresh([message("m1", withPreview(image("shared"), undefined)), message("m2", withPreview(image("shared"), undefined))]);

    expect(document.querySelectorAll('img[src="blob:first"]')).toHaveLength(1);
    expect(document.querySelectorAll('img[src="blob:second"]')).toHaveLength(1);
  });
});
