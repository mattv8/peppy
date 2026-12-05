import { describe, expect, it } from "vitest";
import { fixtureBridge } from "./fixtureBridge";

const WHATSAPP_IDS = ["conv-wa-ana", "conv-wa-weekend", "conv-wa-bakery"];

describe("fixture WhatsApp conversations", () => {
  it("merges the WhatsApp conversations into the snapshot with their network source", async () => {
    const snapshot = await fixtureBridge.load_state();
    const ids = snapshot.conversations.map(conversation => conversation.id);

    expect(ids).toEqual(expect.arrayContaining(WHATSAPP_IDS));
    const ana = snapshot.conversations.find(conversation => conversation.id === "conv-wa-ana");
    expect(ana?.source).toEqual({ kind: "network", network: "whatsapp", accountId: "wa-alex", label: "WhatsApp", accountState: "connected", accountLabel: "Alex Rivera" });
    expect(snapshot.conversations.find(conversation => conversation.id === "conv-wa-bakery")?.source?.accountState).toBe("bad_credentials");
  });

  it("serves WhatsApp history, message windows and search in fixture mode", async () => {
    const history = await fixtureBridge.load_history("conv-wa-weekend", "message-wa-group-4");
    expect(history.messages.map(message => message.id)).toEqual(["message-wa-group-1", "message-wa-group-2", "message-wa-group-3"]);
    expect(history.messages[1]?.networkPlaceholder).toBe("disappearing");

    const window = await fixtureBridge.load_message_window({ conversationId: "conv-wa-ana", messageId: "message-wa-ana-3", direction: "around" });
    expect(window.messages.map(message => message.id)).toContain("message-wa-ana-3");

    const search = await fixtureBridge.search_local({ query: "flour" });
    expect(search.items).toEqual(expect.arrayContaining([expect.objectContaining({ kind: "message", conversationId: "conv-wa-ana" })]));
  });
});
