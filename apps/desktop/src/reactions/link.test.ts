import { describe, expect, it } from "vitest";
import type { MessageView } from "@peppy/desktop-ui/bridge-contracts";
import { linkReactions, NO_REACTIONS } from "./link";

const message = (id: string, body: string, overrides: Partial<MessageView> = {}): MessageView => ({ id, revision: "1", sender: "other", senderAddress: "+15550001", body, timestamp: String(1000 + Number(id.replace(/\D/g, "") || 0)), attachments: [], ...overrides });

describe("linkReactions", () => {
  it("handles duplicate ids, removals, prefixes and unmatched quotes", () => {
    const messages = [
      message("old", "hello world"), message("dup", "hello world"),
      message("dup", "Loved “missing”"), message("r1", "Loved “hello world”"),
      message("r2", "Removed a heart from “hello world”"), message("r3", "Loved “hello…”"),
      message("r4", "Loved “missing”"), message("", "hello world"), message("r5", "Loved “hello world”"),
    ];
    const linked = linkReactions(messages);
    expect(new Map([...linked.notices].map(([id, notice]) => [id, notice.targetId]))).toEqual(new Map([
      ["dup", undefined], ["r1", "old"], ["r2", "old"], ["r3", "old"], ["r4", undefined], ["r5", ""],
    ]));
    expect(linked.badges.has("old")).toBe(true);
  });

  it("does linear message-index work for unmatched exact quotes", () => {
    const reads = (size: number) => {
      let count = 0;
      const items = Array.from({ length: size }, (_, index) =>
        message(String(index), index % 2 ? `Loved “missing${index}”` : `body${index}`));
      const observed = new Proxy(items, { get(target, key, receiver) {
        if (typeof key === "string" && /^\d+$/.test(key)) count += 1;
        return Reflect.get(target, key, receiver);
      } });
      linkReactions(observed);
      return count;
    };
    const small = reads(4000);
    const large = reads(8000);
    expect(large).toBeLessThanOrEqual(small * 2 + 2);
  });
  it("links to the most recent earlier matching non-reaction", () => {
    const linked = linkReactions([message("m1", "hi"), message("m2", "hi", { sender: "self", senderAddress: undefined }), message("m3", "Reacted 😆 to “hi”")]);
    expect(linked.notices.get("m3")).toMatchObject({ reactionId: "m3", targetId: "m2", emoji: "😆" });
    expect(linked.badges.get("m2")).toEqual([{ emoji: "😆", actors: [{ key: "other:+15550001", sender: "other", senderAddress: "+15550001" }], reactionIds: ["m3"] }]);
  });

  it("prefix-matches truncated quotes without targeting reactions or later messages", () => {
    const linked = linkReactions([message("m1", "Did they discuss the NICU at all in the group"), message("m2", "Reacted 😆 to “Did they discuss the NICU at all…”"), message("m3", "Loved “x”"), message("m4", "x")]);
    expect(linked.notices.get("m2")?.targetId).toBe("m1");
    expect(linked.notices.get("m3")?.targetId).toBeUndefined();
  });

  it("badges a multi-line target from an emoji-first reaction", () => {
    const linked = linkReactions([message("m1", "Hey!\n\nyes"), message("m2", "❤️ to “Hey! yes”")]);
    expect(linked.notices.get("m2")).toMatchObject({ reactionId: "m2", targetId: "m1", emoji: "❤️" });
    expect(linked.badges.get("m1")).toEqual([{ emoji: "❤️", actors: [{ key: "other:+15550001", sender: "other", senderAddress: "+15550001" }], reactionIds: ["m2"] }]);
  });

  it("badges the original from an outgoing Google-framed reaction", () => {
    const linked = linkReactions([message("m1", "Thousands. 🤓😍😍😍😍"), message("m2", "\u200A\u200B😂\u200B to “\u200AThousands. 🤓😍😍😍😍\u200A”\u200A", { sender: "self", senderAddress: undefined })]);
    expect(linked.notices.get("m2")).toMatchObject({ reactionId: "m2", targetId: "m1", emoji: "😂" });
    expect(linked.badges.get("m1")).toEqual([{ emoji: "😂", actors: [{ key: "self", sender: "self", senderAddress: undefined }], reactionIds: ["m2"] }]);
  });

  it("links to an original whose body has invisible characters at its edges", () => {
    const linked = linkReactions([message("m1", "\u200BHey\u200B\u200A"), message("m2", "😂 to “Hey”")]);
    expect(linked.notices.get("m2")?.targetId).toBe("m1");
  });

  it("replaces an actor's emoji and removes only that actor", () => {
    const linked = linkReactions([message("m1", "plan?"), message("m2", "Loved “plan?”"), message("m3", "Reacted 😆 to “plan?”"), message("m4", "Reacted 😆 to “plan?”", { senderAddress: "+15550002" }), message("m5", "Removed 😆 from “plan?”")]);
    expect(linked.badges.get("m1")).toEqual([{ emoji: "😆", actors: [{ key: "other:+15550002", sender: "other", senderAddress: "+15550002" }], reactionIds: ["m4"] }]);
  });

  it("groups event IDs for two actors sharing an emoji", () => {
    const linked = linkReactions([message("m1", "plan?"), message("m2", "Loved “plan?”"), message("m3", "Loved “plan?”", { sender: "self", senderAddress: undefined })]);
    expect(linked.badges.get("m1")).toEqual([{ emoji: "❤️", actors: [{ key: "other:+15550001", sender: "other", senderAddress: "+15550001" }, { key: "self", sender: "self", senderAddress: undefined }], reactionIds: ["m2", "m3"] }]);
  });

  it("replaces the same actor's event ID even when the emoji is unchanged", () => {
    const linked = linkReactions([message("m1", "plan?"), message("m2", "Loved “plan?”"), message("m3", "Loved “plan?”")]);
    expect(linked.badges.get("m1")?.[0].reactionIds).toEqual(["m3"]);
    expect(linked.badges.get("m1")?.[0].actors).toHaveLength(1);
    expect(linked.notices.get("m2")).toMatchObject({ reactionId: "m2", targetId: "m1" });
  });

  it("drops superseded event IDs when an actor changes emoji", () => {
    const linked = linkReactions([message("m1", "plan?"), message("m2", "Loved “plan?”"), message("m3", "Reacted 😆 to “plan?”")]);
    expect(linked.badges.get("m1")).toEqual([{ emoji: "😆", actors: [{ key: "other:+15550001", sender: "other", senderAddress: "+15550001" }], reactionIds: ["m3"] }]);
  });

  it("drops the badge when its last actor removes their reaction", () => {
    const linked = linkReactions([message("m1", "plan?"), message("m2", "Loved “plan?”"), message("m3", "Removed ❤️ from “plan?”")]);
    expect(linked.badges.has("m1")).toBe(false);
    expect(linked.notices.get("m2")).toMatchObject({ reactionId: "m2", targetId: "m1" });
    expect(linked.notices.get("m3")).toMatchObject({ reactionId: "m3", targetId: "m1", action: "remove" });
  });

  it("keeps the same actor's event provenance independent across targets", () => {
    const linked = linkReactions([message("m1", "first"), message("m2", "second"), message("m3", "Loved “first”"), message("m4", "Loved “second”"), message("m5", "Reacted 😆 to “first”")]);
    expect(linked.badges.get("m1")?.map(({ emoji, reactionIds }) => ({ emoji, reactionIds }))).toEqual([{ emoji: "😆", reactionIds: ["m5"] }]);
    expect(linked.badges.get("m2")?.map(({ emoji, reactionIds }) => ({ emoji, reactionIds }))).toEqual([{ emoji: "❤️", reactionIds: ["m4"] }]);
  });

  it("keeps unknown senders separate and ignores attachments or subjects", () => {
    const linked = linkReactions([message("m1", "x"), message("m2", "Loved “x”", { senderAddress: undefined }), message("m3", "Loved “x”", { senderAddress: undefined })]);
    expect(linked.badges.get("m1")?.[0].actors).toHaveLength(2);
    expect(linkReactions([message("m4", "Loved “x”", { attachments: [{ id: "a", name: "a", mediaType: "image/png", byteSize: 1, state: "ready" }] })])).toBe(NO_REACTIONS);
    expect(linkReactions([message("m5", "Loved “x”", { subject: "subject" })])).toBe(NO_REACTIONS);
  });
});
