import "./styles.css";
import "@testing-library/jest-dom/vitest";
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { useState } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { ContactAvatarProps } from "./ContactAvatar";

const { avatarRenders } = vi.hoisted(() => ({
  avatarRenders: new Map<string, number>(),
}));

vi.mock("./ContactAvatar", async (importOriginal) => {
  const actual = await importOriginal<typeof import("./ContactAvatar")>();
  return {
    ...actual,
    ContactAvatar: (props: ContactAvatarProps) => {
      avatarRenders.set(props.seed, (avatarRenders.get(props.seed) ?? 0) + 1);
      return actual.ContactAvatar(props);
    },
  };
});

import { ConversationList, type Conversation } from "./index";

function buildConversations(count: number): Conversation[] {
  return Array.from({ length: count }, (_, index) => ({
    id: `conv-${index}`,
    name: `Contact ${index}`,
    preview: `Preview message ${index}`,
    unread: index % 5 === 0 ? 2 : 0,
    pinned: index < 3,
    folder: "inbox",
    avatar: {
      seed: `seed-${index}`,
      kind: "person",
      name: `Contact ${index}`,
    },
    ...(index === count - 1
      ? {
          source: {
            kind: "network" as const,
            network: "whatsapp",
            accountId: "acct-1",
            label: "WhatsApp",
          },
        }
      : {}),
    ...(index === count - 2
      ? {
          recipientlessDraft: true,
          draftOnly: true,
          pinned: false,
        }
      : {}),
  }));
}

function cloneConversations(conversations: Conversation[]): Conversation[] {
  return conversations.map((conversation) => ({
    ...conversation,
    avatar: conversation.avatar ? { ...conversation.avatar } : undefined,
    source: conversation.source ? { ...conversation.source } : undefined,
  }));
}

beforeEach(() => {
  avatarRenders.clear();
});

afterEach(() => {
  cleanup();
  document.body.replaceChildren();
  vi.restoreAllMocks();
});

describe("ConversationList memoization & content-visibility", () => {
  it("re-renders only the 2 selection-changed rows across 600 cloned conversations and invokes fresh inline callbacks", () => {
    const initialConversations = buildConversations(600);
    const firstOnSelect = vi.fn();
    const firstOnPopout = vi.fn();
    const firstOnDelete = vi.fn();

    const { rerender } = render(
      <ConversationList
        conversations={initialConversations}
        selectedId="conv-0"
        onSelect={(id) => firstOnSelect(id)}
        onPopout={(id) => firstOnPopout(id)}
        onDelete={(id) => firstOnDelete(id)}
        onCancelDelete={() => {}}
        onTogglePin={() => {}}
        onRequestFolderChange={() => {}}
        onDismissConfirmation={() => {}}
      />,
    );

    expect(avatarRenders.size).toBe(600);
    avatarRenders.clear();

    const secondOnSelect = vi.fn();
    const secondOnPopout = vi.fn();
    const secondOnDelete = vi.fn();

    rerender(
      <ConversationList
        conversations={cloneConversations(initialConversations)}
        selectedId="conv-1"
        onSelect={(id) => secondOnSelect(id)}
        onPopout={(id) => secondOnPopout(id)}
        onDelete={(id) => secondOnDelete(id)}
        onCancelDelete={() => {}}
        onTogglePin={() => {}}
        onRequestFolderChange={() => {}}
        onDismissConfirmation={() => {}}
      />,
    );

    expect(new Set(avatarRenders.entries())).toEqual(new Set([
      ["seed-0", 1],
      ["seed-1", 1],
    ]));

    expect(document.querySelector('[data-conversation-id="conv-0"]')).not.toHaveAttribute("aria-current");
    expect(document.querySelector('[data-conversation-id="conv-1"]')).toHaveAttribute("aria-current", "location");

    fireEvent.click(document.querySelector<HTMLButtonElement>('[data-conversation-id="conv-5"]')!);
    expect(firstOnSelect).not.toHaveBeenCalled();
    expect(secondOnSelect).toHaveBeenCalledExactlyOnceWith("conv-5");

    fireEvent.click(document.querySelector<HTMLButtonElement>('[data-popout-conversation-id="conv-5"]')!);
    expect(firstOnPopout).not.toHaveBeenCalled();
    expect(secondOnPopout).toHaveBeenCalledExactlyOnceWith("conv-5");

    fireEvent.click(document.querySelector<HTMLButtonElement>('[data-delete-conversation-id="conv-598"]')!);
    expect(firstOnDelete).not.toHaveBeenCalled();
    expect(secondOnDelete).toHaveBeenCalledExactlyOnceWith("conv-598");
  });

  it("skips every row's avatar on an identical-props re-render and re-renders only changed rows on field updates", () => {
    const conversations = buildConversations(600);
    const stableSelect = vi.fn();

    function Host({ items }: { items: Conversation[] }) {
      const [tick, setTick] = useState(0);
      return (
        <div>
          <button type="button" onClick={() => setTick((value) => value + 1)}>
            Tick {tick}
          </button>
          <ConversationList conversations={items} selectedId="conv-0" onSelect={stableSelect} />
        </div>
      );
    }

    const { rerender } = render(<Host items={conversations} />);
    expect(avatarRenders.size).toBe(600);
    avatarRenders.clear();

    fireEvent.click(screen.getByRole("button", { name: "Tick 0" }));
    expect(avatarRenders.size).toBe(0);

    const updated = cloneConversations(conversations);
    updated[42] = { ...updated[42], preview: "Updated preview", unread: 9 };
    rerender(<Host items={updated} />);
    expect([...avatarRenders.entries()]).toEqual([["seed-42", 1]]);

    avatarRenders.clear();
    const avatarAndSourceUpdated = cloneConversations(updated);
    avatarAndSourceUpdated[10] = {
      ...avatarAndSourceUpdated[10],
      avatar: { ...avatarAndSourceUpdated[10].avatar!, photoDataUrl: "data:image/png;base64,AAAA" },
    };
    avatarAndSourceUpdated[599] = {
      ...avatarAndSourceUpdated[599],
      source: { ...avatarAndSourceUpdated[599].source!, label: "WhatsApp Business" },
    };
    rerender(<Host items={avatarAndSourceUpdated} />);
    expect(new Set(avatarRenders.entries())).toEqual(new Set([
      ["seed-10", 1],
      ["seed-599", 1],
    ]));
  });

  it("marks only active/stateful rows with data-row-keep-visible", () => {
    const rows: Conversation[] = [
      { id: "conv-idle", name: "Idle", preview: "Hi", unread: 0 },
      { id: "conv-selected", name: "Selected", preview: "Hi", unread: 0 },
      { id: "conv-confirm", name: "Confirm", preview: "Hi", unread: 0 },
      { id: "conv-pin-pending", name: "PinPending", preview: "Hi", unread: 0 },
      { id: "conv-folder-pending", name: "FolderPending", preview: "Hi", unread: 0 },
      { id: "draft-confirm", name: "DraftConfirm", preview: "Draft", unread: 0, recipientlessDraft: true, draftOnly: true },
      { id: "draft-deleting", name: "DraftDeleting", preview: "Draft", unread: 0, recipientlessDraft: true, draftOnly: true },
      { id: "conv-menu", name: "MenuRow", preview: "Hi", unread: 0 },
    ];

    render(
      <ConversationList
        conversations={rows}
        selectedId="conv-selected"
        onSelect={() => {}}
        onDelete={() => {}}
        onTogglePin={() => {}}
        onRequestFolderChange={() => {}}
        confirmingFolderId="conv-confirm"
        pendingPinId="conv-pin-pending"
        pendingFolderId="conv-folder-pending"
        deleteConfirmationId="draft-confirm"
        deletingId="draft-deleting"
      />,
    );

    const rowOf = (id: string) => document.querySelector<HTMLElement>(`[data-conversation-row="${id}"]`)!;
    expect(rowOf("conv-idle")).not.toHaveAttribute("data-row-keep-visible");
    expect(rowOf("conv-menu")).not.toHaveAttribute("data-row-keep-visible");

    for (const id of [
      "conv-selected",
      "conv-confirm",
      "conv-pin-pending",
      "conv-folder-pending",
      "draft-confirm",
      "draft-deleting",
    ]) {
      expect(rowOf(id)).toHaveAttribute("data-row-keep-visible", "true");
    }

    fireEvent.click(document.querySelector<HTMLButtonElement>('[data-more-conversation-id="conv-menu"]')!);
    expect(rowOf("conv-menu")).toHaveAttribute("data-row-keep-visible", "true");
  });

  describe("row menu availability", () => {
    it("opens the unpin action for a pinned row with only a pin handler", () => {
      const row: Conversation = { id: "row", name: "Row", preview: "Hi", unread: 0, pinned: true };
      render(<ConversationList conversations={[row]} selectedId="" onSelect={() => {}} onTogglePin={() => {}} />);
      const more = document.querySelector<HTMLButtonElement>('[data-more-conversation-id="row"]');
      expect(more).toBeInTheDocument();
      fireEvent.click(more!);
      expect(screen.getByRole("menuitem", { name: "Unpin" })).toBeInTheDocument();
    });

    it("opens the blocked not-spam action for a blocked spam row with only a folder handler", () => {
      const row: Conversation = { id: "row", name: "Row", preview: "Hi", unread: 0, folder: "spam", folderReason: "blocked" };
      render(<ConversationList conversations={[row]} selectedId="" onSelect={() => {}} onRequestFolderChange={() => {}} />);
      const more = document.querySelector<HTMLButtonElement>('[data-more-conversation-id="row"]');
      expect(more).toBeInTheDocument();
      fireEvent.click(more!);
      expect(screen.getByRole("menuitem", { name: "Not spam…" })).toBeInTheDocument();
    });

    const rowMenuMatrix = (["inbox", "archived", "spam"] as const).flatMap((folder) =>
      [false, true].flatMap((draftOnly) =>
        [false, true].flatMap((canTogglePin) =>
          [false, true].map((canChangeFolder) => ({ folder, draftOnly, canTogglePin, canChangeFolder })),
        ),
      ),
    );

    it.each(rowMenuMatrix)(
      "shows the ⋯ exactly when its menu lists an action: $folder draftOnly=$draftOnly pin=$canTogglePin changeFolder=$canChangeFolder",
      ({ folder, draftOnly, canTogglePin, canChangeFolder }) => {
        const row: Conversation = { id: "row", name: "Row", preview: "Hi", unread: 0, folder, draftOnly };
        render(
          <ConversationList
            conversations={[row]}
            selectedId=""
            onSelect={() => {}}
            onTogglePin={canTogglePin ? () => {} : undefined}
            onRequestFolderChange={canChangeFolder ? () => {} : undefined}
          />,
        );

        const more = document.querySelector<HTMLButtonElement>('[data-more-conversation-id="row"]');
        const listsAnAction = !draftOnly && (canChangeFolder || (canTogglePin && folder !== "spam"));
        expect(Boolean(more)).toBe(listsAnAction);
        if (!more) return;

        fireEvent.click(more);
        expect(screen.getAllByRole("menuitem").length).toBeGreaterThan(0);
      },
    );
  });

  it("preserves button anchoring when Shift+F10 fires a synchronous follow-up contextmenu before commit", () => {
    const focusSpy = vi.spyOn(HTMLElement.prototype, "focus");
    const rows: Conversation[] = [{ id: "conv-a", name: "Aurora", preview: "Hi", unread: 0 }];
    render(
      <>
        <input aria-label="Outside input" />
        <ConversationList
          conversations={rows}
          selectedId=""
          onSelect={() => {}}
          onTogglePin={() => {}}
          onRequestFolderChange={() => {}}
        />
      </>,
    );

    const select = document.querySelector<HTMLButtonElement>('[data-conversation-id="conv-a"]')!;
    const more = document.querySelector<HTMLButtonElement>('[data-more-conversation-id="conv-a"]')!;
    select.focus();
    focusSpy.mockClear();

    act(() => {
      select.dispatchEvent(new KeyboardEvent("keydown", { key: "F10", shiftKey: true, bubbles: true, cancelable: true }));
      select.dispatchEvent(new MouseEvent("contextmenu", { clientX: 300, clientY: 400, bubbles: true, cancelable: true }));
    });

    expect(screen.getByRole("menu", { name: "Actions for Aurora" })).toBeInTheDocument();
    expect(focusSpy).toHaveBeenCalledWith({ preventScroll: true, focusVisible: true });
    expect(focusSpy).not.toHaveBeenCalledWith({ preventScroll: true, focusVisible: false });

    fireEvent.keyDown(document.activeElement!, { key: "Escape" });
    expect(more).toHaveFocus();
  });
});
