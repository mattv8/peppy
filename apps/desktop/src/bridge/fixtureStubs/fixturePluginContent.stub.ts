/** Production stand-in for `../fixturePluginContent.ts` (see fixtureBridge.stub.ts). */
import type { UiTree } from "@peppy/desktop-ui/bridge-contracts";

const EMPTY_TREE: UiTree = { version: 1, root: { type: "stack", children: [] } };

export const FIXTURE_WHATSAPP_VIEW_TREE: UiTree = EMPTY_TREE;
export const FIXTURE_WHATSAPP_CHAT_INFO_TREES: Record<string, UiTree> = {};
export const FIXTURE_WHATSAPP_NOT_WHATSAPP_TREE: UiTree = EMPTY_TREE;
export const FIXTURE_WHATSAPP_NO_CONVERSATION_TREE: UiTree = EMPTY_TREE;
