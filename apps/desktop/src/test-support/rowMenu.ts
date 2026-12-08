import { fireEvent, screen, waitFor, within } from "@testing-library/react";
import { expect } from "vitest";

/** Opens a conversation row's menu the way a right-click does and returns it. */
export async function openRowMenu(conversationId: string): Promise<HTMLElement> {
  const select = await waitFor(() => {
    const element = document.querySelector<HTMLElement>(`[data-conversation-row="${conversationId}"] .conversation-select`);
    expect(element).toBeTruthy();
    return element!;
  });
  fireEvent.contextMenu(select);
  return screen.getByRole("menu", { name: /^Actions for / });
}

/** The named item in a conversation row's menu, opened by right-click. */
export async function rowMenuItem(conversationId: string, name: string): Promise<HTMLElement> {
  return within(await openRowMenu(conversationId)).getByRole("menuitem", { name });
}

/** The row's ⋯ button, which anchors the menu and any confirmation. */
export function rowMoreButton(conversationId: string): HTMLButtonElement | null {
  return document.querySelector<HTMLButtonElement>(`[data-more-conversation-id="${conversationId}"]`);
}
