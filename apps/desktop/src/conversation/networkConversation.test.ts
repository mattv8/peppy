import { describe, expect, it } from "vitest";
import type { ConversationSource } from "@peppy/generated/conversation";
import { conversationFeatures, networkAccountStatus, networkAttachTitle, networkAttachmentRefusal, networkComposerPlaceholder, networkPlaceholderDetail, networkPlaceholderTitle, networkSendBlock } from "./networkConversation";

const whatsapp: ConversationSource = { kind: "network", network: "whatsapp", accountId: "acct-1", label: "WhatsApp" };

describe("conversationFeatures", () => {
  it("offers every carrier feature for a carrier conversation", () => {
    expect(conversationFeatures(undefined)).toEqual({ popout: true, typing: true, attachments: true, send: true });
  });

  it("keeps network conversations off popout, typing and attachments, and on for text send", () => {
    expect(conversationFeatures(whatsapp)).toEqual({ popout: false, typing: false, attachments: false, send: true });
  });
});

describe("network account state", () => {
  it("names the account state the way the route badge does", () => {
    expect(networkAccountStatus("connected")).toBe("Connected");
    expect(networkAccountStatus("connecting")).toBe("Connecting");
    expect(networkAccountStatus("logged_out")).toBe("Signed out");
    expect(networkAccountStatus("bad_credentials")).toBe("Needs sign-in");
    expect(networkAccountStatus("paused")).toBe("Paused");
    expect(networkAccountStatus(undefined)).toBeUndefined();
  });

  it("allows send while connected or while the state is not yet known", () => {
    expect(networkSendBlock({ ...whatsapp, accountState: "connected" })).toBeUndefined();
    expect(networkSendBlock(whatsapp)).toBeUndefined();
  });

  it("blocks send with a reason for every other state", () => {
    expect(networkSendBlock({ ...whatsapp, accountState: "logged_out" })).toBe("Signed out of WhatsApp");
    expect(networkSendBlock({ ...whatsapp, accountState: "bad_credentials" })).toBe("WhatsApp needs sign-in");
    expect(networkSendBlock({ ...whatsapp, accountState: "paused" })).toBe("WhatsApp is paused");
    expect(networkSendBlock({ ...whatsapp, accountState: "connecting" })).toBe("WhatsApp is connecting");
  });
});

describe("network placeholder copy", () => {
  it("names each placeholder without showing its content", () => {
    expect(networkPlaceholderTitle("disappearing")).toBe("Disappearing message");
    expect(networkPlaceholderTitle("view_once")).toBe("View-once photo");
    expect(networkPlaceholderTitle("unsupported")).toBe("Unsupported message");
    expect(networkPlaceholderDetail("WhatsApp")).toBe("Open WhatsApp on your phone to see it.");
  });
});

describe("network conversation copy", () => {
  it("names the network in the composer placeholder and the attach title", () => {
    expect(networkComposerPlaceholder("Rivera family", "WhatsApp")).toBe("Message Rivera family on WhatsApp");
    expect(networkAttachTitle("WhatsApp")).toBe("Photos and files can't be sent to WhatsApp yet");
  });

  it("refuses plugin attachments with a plain notice", () => {
    expect(networkAttachmentRefusal("WhatsApp")).toBe("Photos can't be sent to WhatsApp yet.");
  });
});
