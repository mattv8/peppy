import "@testing-library/jest-dom/vitest";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { App } from "./App";
import { bridge, fixtureBridge, type DesktopSnapshot } from "./bridge/bridge";
import { deferred } from "./test-support/appFixtures";
import { rowMenuItem, rowMoreButton } from "./test-support/rowMenu";

let snapshot: DesktopSnapshot;

beforeEach(async () => {
  vi.restoreAllMocks();
  snapshot = { ...structuredClone(await fixtureBridge.load_state()), mode: "native" };
  vi.spyOn(bridge, "load_state").mockImplementation(async (conversationId) => ({
    ...structuredClone(snapshot), activeConversationId: conversationId ?? snapshot.activeConversationId,
  }));
  vi.spyOn(bridge, "subscribe").mockReturnValue(() => undefined);
  vi.spyOn(bridge, "subscribe_lifecycle").mockReturnValue(() => undefined);
  vi.spyOn(bridge, "subscribe_lifecycle_finished").mockReturnValue(() => undefined);
  vi.spyOn(bridge, "set_notification_context").mockResolvedValue();
  vi.spyOn(bridge, "mark_seen").mockResolvedValue();
  vi.spyOn(bridge, "mark_all_read").mockResolvedValue("0");
  vi.spyOn(bridge, "search_local").mockImplementation(fixtureBridge.search_local);
});

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

const mirrorFolderChanges = () => vi.spyOn(bridge, "set_conversation_folder").mockImplementation(async (id, folder) => {
  snapshot = { ...snapshot, conversations: snapshot.conversations.map((conversation) => conversation.id === id ? { ...conversation, folder } : conversation) };
});

const withFolder = (id: string, folder: "inbox" | "archived" | "spam", unread?: number) => {
  snapshot = { ...snapshot, conversations: snapshot.conversations.map((conversation) => conversation.id === id ? { ...conversation, folder, ...(unread === undefined ? {} : { unread }) } : conversation) };
};

const rowButton = async (id: string) => {
  await waitFor(() => expect(document.querySelector(`[data-conversation-id="${id}"]`)).toBeInTheDocument());
  return document.querySelector<HTMLButtonElement>(`[data-conversation-id="${id}"]`)!;
};

const chooseFolder = (label: RegExp) => {
  fireEvent.click(document.getElementById("conversation-folder-trigger")!);
  fireEvent.click(screen.getByRole("menuitemradio", { name: label }));
};

const folderNotice = () => document.getElementById("conversation-folder-notice")!;

describe("App conversation folders", () => {
  it("confirms archiving, filters the Inbox row, and undoes it", async () => {
    const target = snapshot.conversations[0];
    const changeFolder = vi.spyOn(bridge, "set_conversation_folder").mockImplementation(async (id, folder) => {
      snapshot = { ...snapshot, conversations: snapshot.conversations.map((conversation) => conversation.id === id ? { ...conversation, folder } : conversation) };
    });
    render(<App hostKind="browser" />);

    fireEvent.click(await rowMenuItem(target.id, "Archive…"));
    const confirmation = await screen.findByRole("dialog", { name: /^Archive the conversation with .* on all synced devices\?$/ });
    expect(confirmation).toHaveTextContent(/Archive the conversation with .+ on all synced devices\?/);
    fireEvent.click(within(confirmation).getByRole("button", { name: "Archive" }));

    await waitFor(() => expect(changeFolder).toHaveBeenCalledWith(target.id, "archived"));
    await waitFor(() => expect(document.querySelector(`[data-conversation-row="${target.id}"]`)).not.toBeInTheDocument());
    await waitFor(() => expect(document.getElementById("conversation-folder-notice")).toHaveTextContent(/Archived .+\./));
    fireEvent.click(within(document.getElementById("conversation-folder-notice")!).getByRole("button", { name: "Undo" }));
    await waitFor(() => expect(changeFolder).toHaveBeenLastCalledWith(target.id, "inbox"));
  });

  it("cancels archive confirmation with Cancel and Escape, returning focus to the row's ⋯", async () => {
    const changeFolder = vi.spyOn(bridge, "set_conversation_folder").mockResolvedValue();
    const target = snapshot.conversations[0];
    render(<App hostKind="browser" />);
    fireEvent.click(await rowMenuItem(target.id, "Archive…"));
    fireEvent.click(within(await screen.findByRole("dialog")).getByRole("button", { name: "Cancel" }));
    expect(changeFolder).not.toHaveBeenCalled();
    fireEvent.click(await rowMenuItem(target.id, "Archive…"));
    await screen.findByRole("dialog");
    fireEvent.keyDown(document, { key: "Escape" });
    expect(changeFolder).not.toHaveBeenCalled();
    await waitFor(() => expect(rowMoreButton(target.id)).toHaveFocus());
  });

  it("offers no row menu while the vault is locked", async () => {
    snapshot = { ...snapshot, encryption: { state: "locked" } };
    render(<App hostKind="browser" />);
    const row = await rowButton(snapshot.conversations[0].id);
    expect(rowMoreButton(snapshot.conversations[0].id)).toBeNull();
    expect(fireEvent.contextMenu(row)).toBe(true);
    expect(screen.queryByRole("menu", { name: /^Actions for / })).not.toBeInTheDocument();
  });

  it("offers no row menu while the app lock is engaged", async () => {
    vi.spyOn(bridge, "get_app_lock_status").mockResolvedValue({ enabled: true, locked: true, storageAvailable: true, pending: false });
    const values = new Map([["peppy.setup.mode", "self-hosted"]]);
    vi.stubGlobal("localStorage", { getItem: (key: string) => values.get(key) ?? null, setItem: (key: string, value: string) => values.set(key, value), removeItem: (key: string) => values.delete(key) });
    render(<App hostKind="native" />);
    await rowButton(snapshot.conversations[0].id);
    await waitFor(() => expect(document.querySelector("[data-more-conversation-id]")).toBeNull());
  });

  it("filters folders and moves an archived conversation back to Inbox without confirmation", async () => {
    const target = snapshot.conversations[0];
    snapshot = { ...snapshot, conversations: snapshot.conversations.map((conversation) => conversation.id === target.id ? { ...conversation, folder: "archived" } : conversation) };
    const changeFolder = vi.spyOn(bridge, "set_conversation_folder").mockImplementation(async (id, folder) => {
      snapshot = { ...snapshot, conversations: snapshot.conversations.map((conversation) => conversation.id === id ? { ...conversation, folder } : conversation) };
    });
    render(<App hostKind="browser" />);
    const folderTrigger = await waitFor(() => {
      const button = document.getElementById("conversation-folder-trigger");
      expect(button).toBeTruthy();
      return button!;
    });
    fireEvent.click(folderTrigger);
    fireEvent.click(screen.getByRole("menuitemradio", { name: /Archived/ }));
    await waitFor(() => expect(document.querySelector(`[data-conversation-row="${target.id}"]`)).toBeInTheDocument());
    fireEvent.click(await rowMenuItem(target.id, "Move to Inbox"));
    await waitFor(() => expect(changeFolder).toHaveBeenCalledWith(target.id, "inbox"));
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  });

  it("confirms marking as spam with the spam copy and reports a toast", async () => {
    const target = snapshot.conversations[0];
    const changeFolder = mirrorFolderChanges();
    render(<App hostKind="browser" />);
    fireEvent.click(await rowMenuItem(target.id, "Mark as spam…"));
    const confirmation = await screen.findByRole("dialog", { name: /^Mark .* as spam on all synced devices\?$/ });
    expect(confirmation).toHaveTextContent(/Mark .+ as spam on all synced devices\?/);
    expect(confirmation).toHaveTextContent("It moves to Spam and stops desktop notifications. The number isn't blocked on your phone or reported to your carrier.");
    expect(changeFolder).not.toHaveBeenCalled();
    fireEvent.click(within(confirmation).getByRole("button", { name: "Mark as spam" }));
    await waitFor(() => expect(changeFolder).toHaveBeenCalledWith(target.id, "spam"));
    await waitFor(() => expect(folderNotice()).toHaveTextContent(/Marked .+ as spam\./));
    expect(within(folderNotice()).getByRole("button", { name: "Undo" })).toBeInTheDocument();
  });

  it("shows the archive error toast and retries the bridge call", async () => {
    const target = snapshot.conversations[0];
    let attempts = 0;
    const changeFolder = vi.spyOn(bridge, "set_conversation_folder").mockImplementation(async (id, folder) => {
      attempts += 1;
      if (attempts === 1) throw new Error("offline");
      snapshot = { ...snapshot, conversations: snapshot.conversations.map((conversation) => conversation.id === id ? { ...conversation, folder } : conversation) };
    });
    render(<App hostKind="browser" />);
    fireEvent.click(await rowMenuItem(target.id, "Archive…"));
    fireEvent.click(within(await screen.findByRole("dialog", { name: /^Archive the conversation with .* on all synced devices\?$/ })).getByRole("button", { name: "Archive" }));
    await waitFor(() => expect(folderNotice()).toHaveTextContent(/Couldn't archive .+\./));
    expect(folderNotice()).toHaveAttribute("role", "alert");
    expect(changeFolder).toHaveBeenCalledTimes(1);
    fireEvent.click(within(folderNotice()).getByRole("button", { name: "Retry" }));
    await waitFor(() => expect(changeFolder).toHaveBeenCalledTimes(2));
    expect(changeFolder).toHaveBeenLastCalledWith(target.id, "archived");
    await waitFor(() => expect(folderNotice()).toHaveTextContent(/Archived .+\./));
    await waitFor(() => expect(document.querySelector(`[data-conversation-row="${target.id}"]`)).not.toBeInTheDocument());
  });

  it("clears the selected archived conversation without opening another and focuses the next row", async () => {
    const target = snapshot.conversations[0];
    const next = snapshot.conversations[1];
    const others = snapshot.conversations.slice(1);
    const otherMessageIds = others.flatMap((conversation) => conversation.messages.map((message) => message.id));
    mirrorFolderChanges();
    render(<App hostKind="browser" />);
    await waitFor(() => expect(document.querySelector(`[data-conversation-id="${target.id}"][aria-current="location"]`)).toBeInTheDocument());
    await rowButton(next.id);
    const seenBefore = vi.mocked(bridge.mark_seen).mock.calls.length;
    const loadedBefore = vi.mocked(bridge.load_state).mock.calls.length;

    fireEvent.click(await rowMenuItem(target.id, "Archive…"));
    fireEvent.click(within(await screen.findByRole("dialog", { name: /^Archive the conversation with .* on all synced devices\?$/ })).getByRole("button", { name: "Archive" }));

    await waitFor(() => expect(document.querySelector(`[data-conversation-row="${target.id}"]`)).not.toBeInTheDocument());
    await waitFor(() => expect(document.querySelector(`[data-conversation-id="${next.id}"]`)).toHaveFocus());
    expect(document.querySelector('[aria-current="location"]')).toBeNull();
    expect(document.querySelector(".conversation-row.selected")).toBeNull();
    expect(vi.mocked(bridge.load_state).mock.calls.slice(loadedBefore).some(([id]) => others.some((conversation) => conversation.id === id))).toBe(false);
    const seenAfter = vi.mocked(bridge.mark_seen).mock.calls.slice(seenBefore).flatMap(([ids]) => ids);
    expect(seenAfter.filter((id) => otherMessageIds.includes(id))).toEqual([]);
  });

  it("shows the empty labels for the archived and spam views", async () => {
    render(<App hostKind="browser" />);
    await rowButton(snapshot.conversations[0].id);
    chooseFolder(/Archived/);
    expect(await screen.findByText("No archived conversations")).toBeInTheDocument();
    chooseFolder(/Spam/);
    expect(await screen.findByText("No spam conversations")).toBeInTheDocument();
  });

  it("counts only inbox unread messages for Mark all read", async () => {
    const [inbox, archived, spam] = snapshot.conversations;
    withFolder("conv-wa-ana", "inbox", 0);
    withFolder("conv-wa-weekend", "inbox", 0);
    withFolder(inbox.id, "inbox", 2);
    withFolder(archived.id, "archived", 3);
    withFolder(spam.id, "spam", 5);
    render(<App hostKind="browser" />);
    const action = await screen.findByRole("button", { name: "Mark all as read" });
    expect(action).toBeEnabled();
    expect(document.getElementById("mark-all-read-count")).toHaveTextContent("2 unread messages");
  });

  it("disables Mark all read when only archived and spam conversations are unread", async () => {
    const [inbox, archived, spam] = snapshot.conversations;
    withFolder("conv-wa-ana", "inbox", 0);
    withFolder("conv-wa-weekend", "inbox", 0);
    withFolder(inbox.id, "inbox", 0);
    withFolder(archived.id, "archived", 3);
    withFolder(spam.id, "spam", 5);
    render(<App hostKind="browser" />);
    expect(await screen.findByRole("button", { name: "Mark all as read" })).toBeDisabled();
  });

  it("switches to Archived when search opens an archived conversation", async () => {
    const target = snapshot.conversations[1];
    withFolder(target.id, "archived");
    render(<App hostKind="browser" />);
    await rowButton(snapshot.conversations[0].id);
    vi.mocked(bridge.search_local).mockImplementation(async ({ query }) => ({
      query,
      items: [{ kind: "conversation", conversationId: target.id, title: target.name, subtitle: target.preview }],
      indexState: "ready",
      hasMore: { conversation: false, message: false, contact: false },
    }));
    fireEvent.change(screen.getByRole("combobox", { name: "Search Peppy" }), { target: { value: target.name } });
    await waitFor(() => expect(document.querySelector("[data-search-hit]")).not.toBeNull());
    fireEvent.click(document.querySelector<HTMLElement>("[data-search-hit]")!);
    await waitFor(() => expect(document.getElementById("conversation-folder-trigger")).toHaveTextContent("Archived"));
    expect(await rowButton(target.id)).toHaveAttribute("aria-current", "location");
  });

  it("moves a spam conversation out of Spam without confirmation", async () => {
    const target = snapshot.conversations[1];
    withFolder(target.id, "spam");
    const changeFolder = mirrorFolderChanges();
    render(<App hostKind="browser" />);
    await rowButton(snapshot.conversations[0].id);
    chooseFolder(/Spam/);
    fireEvent.click(await rowMenuItem(target.id, "Not spam"));
    await waitFor(() => expect(changeFolder).toHaveBeenCalledWith(target.id, "inbox"));
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
    await waitFor(() => expect(folderNotice()).toHaveTextContent(/Moved .+ out of Spam\./));
  });

  it("moves marked spam from the row and header immediately", async () => {
    const target = snapshot.conversations[0];
    snapshot = { ...snapshot, conversations: snapshot.conversations.map(conversation => conversation.id === target.id ? { ...conversation, folder: "spam", folderReason: "marked" } : conversation) };
    const changeFolder = mirrorFolderChanges();
    render(<App hostKind="browser" />);
    await rowButton(target.id);
    chooseFolder(/Spam/);
    fireEvent.click(await rowMenuItem(target.id, "Not spam"));
    await waitFor(() => expect(changeFolder).toHaveBeenCalledWith(target.id, "inbox"));

    cleanup();
    snapshot = { ...snapshot, conversations: snapshot.conversations.map(conversation => conversation.id === target.id ? { ...conversation, folder: "spam", folderReason: "marked" } : conversation) };
    changeFolder.mockClear();
    render(<App hostKind="browser" />);
    await waitFor(() => expect(document.getElementById("header-not-spam")).toBeInTheDocument());
    fireEvent.click(document.getElementById("header-not-spam")!);
    await waitFor(() => {
      expect(changeFolder).toHaveBeenCalledTimes(1);
      expect(changeFolder).toHaveBeenCalledWith(target.id, "inbox");
    });
  });

  it("confirms blocked spam from the row, requests unblock, and shows the toast", async () => {
    const target = snapshot.conversations[0];
    snapshot = { ...snapshot, conversations: snapshot.conversations.map(conversation => conversation.id === target.id ? { ...conversation, folder: "spam", folderReason: "blocked", canUnblock: true } : conversation) };
    const request = vi.spyOn(bridge, "request_sender_unblock").mockImplementation(async id => {
      snapshot = { ...snapshot, conversations: snapshot.conversations.map(conversation => conversation.id === id ? { ...conversation, folder: "inbox", unblock: "pending" } : conversation) };
    });
    render(<App hostKind="browser" />);
    await rowButton(target.id);
    chooseFolder(/Spam/);
    fireEvent.click(await rowMenuItem(target.id, "Not spam…"));
    const dialog = await screen.findByRole("dialog", { name: /Unblock .* on your phone\?/ });
    fireEvent.click(within(dialog).getByRole("button", { name: "Unblock" }));
    await waitFor(() => expect(request).toHaveBeenCalledWith(target.id));
    await waitFor(() => expect(document.getElementById("sender-unblock-notice")).toHaveTextContent(/Unblocking .+ on your phone\./));
  });

  it("confirms blocked spam from the header", async () => {
    const target = snapshot.conversations[0];
    snapshot = { ...snapshot, conversations: snapshot.conversations.map(conversation => conversation.id === target.id ? { ...conversation, folder: "spam", folderReason: "blocked", canUnblock: true } : conversation) };
    const request = vi.spyOn(bridge, "request_sender_unblock").mockResolvedValue();
    render(<App hostKind="browser" />);
    await waitFor(() => expect(document.getElementById("header-not-spam")).toBeInTheDocument());
    const action = document.getElementById("header-not-spam")!;
    expect(action).toHaveAttribute("aria-haspopup", "dialog");
    fireEvent.click(action);
    fireEvent.click(within(await screen.findByRole("dialog", { name: /Unblock .* on your phone\?/ })).getByRole("button", { name: "Unblock" }));
    await waitFor(() => expect(request).toHaveBeenCalledWith(target.id));
  });


  it("retries a failed unblock request and offers Close only without the capability", async () => {
    const target = snapshot.conversations[0];
    snapshot = { ...snapshot, conversations: snapshot.conversations.map(conversation => conversation.id === target.id ? { ...conversation, folder: "spam", folderReason: "blocked", canUnblock: true } : conversation) };
    let attempts = 0;
    const request = vi.spyOn(bridge, "request_sender_unblock").mockImplementation(async () => { attempts += 1; if (attempts === 1) throw new Error("offline"); });
    render(<App hostKind="browser" />);
    await rowButton(target.id);
    chooseFolder(/Spam/);
    fireEvent.click(await rowMenuItem(target.id, "Not spam…"));
    fireEvent.click(within(await screen.findByRole("dialog", { name: /Unblock .* on your phone\?/ })).getByRole("button", { name: "Unblock" }));
    await waitFor(() => expect(request).toHaveBeenCalledTimes(1));
    await waitFor(() => expect(document.getElementById("sender-unblock-notice")).toHaveTextContent(/Couldn't unblock .+\./));
    fireEvent.click(within(document.getElementById("sender-unblock-notice")!).getByRole("button", { name: "Retry" }));
    await waitFor(() => expect(request).toHaveBeenCalledTimes(2));

    cleanup();
    snapshot = { ...snapshot, conversations: snapshot.conversations.map(conversation => conversation.id === target.id ? { ...conversation, folder: "spam", folderReason: "blocked", canUnblock: false } : conversation) };
    render(<App hostKind="browser" />);
    await rowButton(target.id);
    chooseFolder(/Spam/);
    fireEvent.click(await rowMenuItem(target.id, "Not spam…"));
    const unavailable = await screen.findByRole("dialog", { name: /Your phone can't unblock .* yet\./ });
    expect(within(unavailable).getByRole("button", { name: "Close" })).toBeInTheDocument();
    expect(within(unavailable).queryByRole("button", { name: "Unblock" })).not.toBeInTheDocument();
  });

  it("ignores a second Not spam choice on the next row within the settle window", async () => {
    const [, first, second] = snapshot.conversations;
    withFolder(first.id, "spam");
    withFolder(second.id, "spam");
    const changeFolder = mirrorFolderChanges();
    render(<App hostKind="browser" />);
    await rowButton(snapshot.conversations[0].id);
    chooseFolder(/Spam/);
    fireEvent.click(await rowMenuItem(first.id, "Not spam"));
    await waitFor(() => expect(changeFolder).toHaveBeenCalledWith(first.id, "inbox"));
    await waitFor(() => expect(document.querySelector("[data-conversation-pending]")).toBeNull());
    const nextItem = await rowMenuItem(second.id, "Not spam");
    expect(nextItem).not.toHaveAttribute("aria-disabled");
    fireEvent.click(nextItem);
    expect(changeFolder).toHaveBeenCalledTimes(1);
  });

  it("closes an open confirmation from the row's ⋯ and keeps focus there", async () => {
    const target = snapshot.conversations[0];
    const changeFolder = vi.spyOn(bridge, "set_conversation_folder").mockResolvedValue();
    render(<App hostKind="browser" />);
    fireEvent.click(await rowMenuItem(target.id, "Archive…"));
    const confirmation = await screen.findByRole("dialog", { name: /^Archive the conversation with/ });
    expect(document.querySelector(`[data-conversation-row="${target.id}"]`)).toHaveAttribute("data-row-menu", "confirming");
    expect(within(confirmation).getByRole("button", { name: "Archive" })).toHaveFocus();
    const more = rowMoreButton(target.id)!;
    fireEvent.click(more);
    await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
    expect(more).toHaveFocus();
    expect(screen.queryByRole("menu")).not.toBeInTheDocument();
    expect(changeFolder).not.toHaveBeenCalled();
  });

  it("makes other rows wait while an unblock request is in flight", async () => {
    const [first, second] = snapshot.conversations;
    for (const target of [first, second]) {
      snapshot = { ...snapshot, conversations: snapshot.conversations.map(conversation => conversation.id === target.id ? { ...conversation, folder: "spam", folderReason: "blocked", canUnblock: true } : conversation) };
    }
    const unblock = deferred<void>();
    const request = vi.spyOn(bridge, "request_sender_unblock").mockReturnValue(unblock.promise);
    render(<App hostKind="browser" />);
    await rowButton(first.id);
    chooseFolder(/Spam/);
    fireEvent.click(await rowMenuItem(first.id, "Not spam…"));
    fireEvent.click(within(await screen.findByRole("dialog", { name: /Unblock .* on your phone\?/ })).getByRole("button", { name: "Unblock" }));
    await waitFor(() => expect(document.querySelector(`[data-conversation-row="${first.id}"] [data-conversation-pending="folder"]`)).toBeInTheDocument());

    const item = await rowMenuItem(second.id, "Not spam…");
    expect(item).toHaveAttribute("aria-disabled", "true");
    expect(document.getElementById("conversation-row-menu-note")).toHaveTextContent("Waiting for the last change to save.");
    fireEvent.click(item);
    expect(screen.getAllByRole("dialog")).toHaveLength(1);
    expect(request).toHaveBeenCalledTimes(1);

    await act(async () => unblock.resolve());
  });

  it("keeps the header's unblock confirmation off the list row", async () => {
    const target = snapshot.conversations[0];
    snapshot = { ...snapshot, conversations: snapshot.conversations.map(conversation => conversation.id === target.id ? { ...conversation, folder: "spam", folderReason: "blocked", canUnblock: true } : conversation) };
    render(<App hostKind="browser" />);
    await rowButton(target.id);
    chooseFolder(/Spam/);
    await waitFor(() => expect(document.getElementById("header-not-spam")).toBeInTheDocument());
    fireEvent.click(document.getElementById("header-not-spam")!);
    await screen.findByRole("dialog", { name: /Unblock .* on your phone\?/ });
    expect(document.querySelector('.conversation-row[data-row-menu="confirming"]')).toBeNull();
  });
});
