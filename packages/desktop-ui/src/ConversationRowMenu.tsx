import type { ReactElement } from "react";
import { ActionMenu, actionMenuPosition, type ActionMenuAnchor, type ActionMenuDismissal, type ActionMenuItem } from "./ActionMenu";

export const CONVERSATION_ROW_MENU_ID = "conversation-row-menu";
const CONVERSATION_ROW_MENU_NOTE_ID = "conversation-row-menu-note";
export type ConversationRowMenuAction = "pin" | "unpin" | "rename-me" | "rename-everyone" | "clear-nickname" | "archive" | "restore" | "spam" | "not-spam";
export type ConversationRowMenuItem = ActionMenuItem & { action: ConversationRowMenuAction; opensDialog: boolean };
export type ConversationRowMenuEntry = ConversationRowMenuItem | "separator";
export type ConversationRowMenuAnchor = ActionMenuAnchor;
export type ConversationRowMenuDismissal = ActionMenuDismissal;
export type ConversationRowMenuProps = {
  conversationId: string;
  conversationName: string;
  entries: ConversationRowMenuEntry[];
  anchor: ConversationRowMenuAnchor;
  trigger: HTMLElement;
  unavailableReason?: string;
  focusLast?: boolean;
  onSelect(item: ConversationRowMenuItem): void;
  onDismiss(reason: ConversationRowMenuDismissal): void;
};
export const conversationRowMenuPosition = actionMenuPosition;

export function ConversationRowMenu({ conversationId, conversationName, ...props }: ConversationRowMenuProps): ReactElement {
  return <ActionMenu {...props} id={CONVERSATION_ROW_MENU_ID} label={`Actions for ${conversationName}`} noteId={CONVERSATION_ROW_MENU_NOTE_ID} rootAttributes={{ "data-conversation-menu-for": conversationId }} itemAttribute="data-conversation-menu-action" />;
}
