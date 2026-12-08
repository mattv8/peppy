import { describe, expect, it } from "vitest";
import { createHost } from "./appHost";

/** The error a host method throws, or fails the test when it returns. */
const refusal = (run: () => unknown) => {
  try {
    run();
  } catch (error) {
    return error;
  }
  throw new Error("expected the host to refuse");
};

const rowOf = (host: ReturnType<typeof createHost>, id: string) => host.load(id).conversations.find(conversation => conversation.id === id);

describe("app test host recipient moves", () => {
  it("keeps a history-less draft in place on a recipient change", () => {
    const host = createHost();
    const first = host.save({ id: "", conversationId: "", text: "draft", recipientIds: ["+15555550911"], attachmentIds: [], expectedRevision: "0" });
    const second = host.save({ id: first.id, conversationId: first.conversationId, text: "draft", recipientIds: ["+15555550912"], attachmentIds: [], expectedRevision: first.revision });
    expect(second).toMatchObject({ id: first.id, conversationId: first.conversationId, recipientIds: ["+15555550912"] });
  });

  it("moves a history-less draft into the draft that already holds its new recipients, at that draft's revision plus one", () => {
    const host = createHost();
    const other = host.save({ id: "", conversationId: "", text: "other", recipientIds: ["+15555550921"], attachmentIds: [], expectedRevision: "0" });
    let source = host.save({ id: "", conversationId: "", text: "draft", recipientIds: ["+15555550920"], attachmentIds: [], expectedRevision: "0" });
    source = host.save({ id: source.id, conversationId: source.conversationId, text: "draft", recipientIds: ["+15555550920"], attachmentIds: [], expectedRevision: source.revision });
    source = host.save({ id: source.id, conversationId: source.conversationId, text: "draft", recipientIds: ["+15555550920"], attachmentIds: [], expectedRevision: source.revision });
    const moved = host.save({ id: source.id, conversationId: source.conversationId, text: "draft", recipientIds: ["+15555550921"], attachmentIds: ["file-1"], expectedRevision: source.revision });
    expect(moved).toMatchObject({ id: other.id, conversationId: other.conversationId, revision: "2", text: "other\n\ndraft", attachmentIds: ["file-1"] });
    expect(refusal(() => host.save({ id: source.id, conversationId: source.conversationId, text: "late", recipientIds: [], attachmentIds: [], expectedRevision: source.revision })))
      .toMatchObject({ code: "draft-moved", details: { draftId: other.id, currentRevision: "2" } });
  });

  it("issues a conversation's first draft id as draft-<conversation>, and never reissues a displaced or discarded id", () => {
    const host = createHost();
    const first = host.save({ id: "", conversationId: "aurora", text: "reply", recipientIds: [], attachmentIds: [], expectedRevision: "0" });
    expect(first.id).toBe("draft-aurora");

    const opened = host.beginComposeIntent({ conversationId: "aurora", recipientIds: ["+15555550965"] });
    host.save({ id: opened.id, conversationId: "aurora", text: "reply", recipientIds: ["+15555550966"], attachmentIds: [], expectedRevision: opened.revision });
    const second = host.save({ id: "", conversationId: "aurora", text: "again", recipientIds: [], attachmentIds: [], expectedRevision: "0" });
    expect(second.id).not.toBe(first.id);

    host.discard({ id: second.id, conversationId: "aurora", expectedRevision: second.revision });
    const third = host.save({ id: "", conversationId: "aurora", text: "later", recipientIds: [], attachmentIds: [], expectedRevision: "0" });
    expect(third.id).not.toBe(first.id);
    expect(third.id).not.toBe(second.id);
    expect(refusal(() => host.save({ id: first.id, conversationId: "aurora", text: "late", recipientIds: [], attachmentIds: [], expectedRevision: first.revision })))
      .toMatchObject({ code: "draft-moved" });
  });

  it("stores a recipient that is not phone-shaped exactly as given", () => {
    const host = createHost();
    const saved = host.save({ id: "", conversationId: "", text: "", recipientIds: ["short code / 1"], attachmentIds: [], expectedRevision: "0" });
    expect(saved.recipientIds).toEqual(["short code / 1"]);
  });

  it("joins identical nonempty bodies with a blank line when a move merges them", () => {
    const host = createHost();
    const lower = host.save({ id: "", conversationId: "", text: "same", recipientIds: ["+15555550934"], attachmentIds: [], expectedRevision: "0" });
    const source = host.save({ id: "", conversationId: "", text: "same", recipientIds: ["+15555550935"], attachmentIds: [], expectedRevision: "0" });
    const merged = host.save({ id: source.id, conversationId: source.conversationId, text: "same", recipientIds: ["+15555550934"], attachmentIds: [], expectedRevision: source.revision });
    expect(merged).toMatchObject({ id: lower.id, text: "same\n\nsame" });
  });

  it("keeps a flag-off reply on its conversation even when recipients match another draft", () => {
    const host = createHost();
    const candidate = host.save({ id: "", conversationId: "", text: "candidate", recipientIds: ["+15555550941", "+15555550942"], attachmentIds: [], expectedRevision: "0" });
    const reply = host.save({ id: "", conversationId: "aurora", text: "reply", recipientIds: [], attachmentIds: [], expectedRevision: "0" });
    const changed = host.save({ id: reply.id, conversationId: "aurora", text: "reply", recipientIds: ["+15555550942", "+15555550941"], attachmentIds: [], expectedRevision: reply.revision });
    expect(changed).toMatchObject({ id: reply.id, conversationId: "aurora", recipientIds: ["+15555550942", "+15555550941"], revision: "2" });
    expect(host.drafts.get(candidate.conversationId)).toEqual(candidate);
  });

  it("keeps an intent draft in place for an unchanged, reordered or duplicated recipient set, and refuses to clear its last recipient beside a recipientless draft", () => {
    const host = createHost();
    const candidate = host.save({ id: "", conversationId: "", text: "candidate", recipientIds: ["+15555550951", "+15555550952"], attachmentIds: [], expectedRevision: "0" });
    const opened = host.beginComposeIntent({ conversationId: "aurora", recipientIds: ["+15555550951", "+15555550952"] });
    const reordered = host.save({ id: opened.id, conversationId: "aurora", text: "a", recipientIds: ["+1 (555) 555-0952", "+15555550951"], attachmentIds: [], expectedRevision: opened.revision });
    expect(reordered).toMatchObject({ id: opened.id, conversationId: "aurora" });
    const duplicated = host.save({ id: reordered.id, conversationId: "aurora", text: "b", recipientIds: ["+15555550951", "+15555550952", "+15555550951"], attachmentIds: [], expectedRevision: reordered.revision });
    expect(duplicated).toMatchObject({ id: opened.id, conversationId: "aurora" });
    const cleared = host.save({ id: duplicated.id, conversationId: "aurora", text: "", recipientIds: [], attachmentIds: [], expectedRevision: duplicated.revision });
    expect(cleared).toMatchObject({ id: opened.id, conversationId: "aurora", recipientIds: [] });
    expect(host.drafts.get(candidate.conversationId)).toEqual(candidate);

    host.save({ id: "", conversationId: "", text: "", recipientIds: [], attachmentIds: [], expectedRevision: "0" });
    const reopened = host.beginComposeIntent({ conversationId: "aurora", recipientIds: ["+15555550952"] });
    expect(refusal(() => host.save({ id: reopened.id, conversationId: "aurora", text: "", recipientIds: [], attachmentIds: [], expectedRevision: reopened.revision })))
      .toMatchObject({ code: "recipientless-draft-exists" });
  });

  it("does not redirect the first save explicitly addressed to a conversation", () => {
    const host = createHost();
    const candidate = host.save({ id: "", conversationId: "", text: "candidate", recipientIds: ["+15555550961"], attachmentIds: [], expectedRevision: "0" });
    const first = host.save({ id: "", conversationId: "aurora", text: "first", recipientIds: ["+15555550961"], attachmentIds: [], expectedRevision: "0" });
    expect(first).toMatchObject({ conversationId: "aurora", text: "first", recipientIds: ["+15555550961"] });
    expect(host.drafts.get(candidate.conversationId)).toEqual(candidate);
  });

  it("forks a marked history draft at source revision plus one, then merges it into a lower-revision draft at that draft's revision plus one", () => {
    const host = createHost();
    const origin = host.beginComposeIntent({ conversationId: "aurora", recipientIds: ["+15555550931"] });
    let source = origin;
    for (const text of ["one", "two", "three"]) {
      source = host.save({ id: source.id, conversationId: "aurora", text, recipientIds: ["+15555550931"], attachmentIds: [], expectedRevision: source.revision });
    }
    const fork = host.save({ id: source.id, conversationId: "aurora", text: "same", recipientIds: ["+15555550932"], attachmentIds: [], expectedRevision: source.revision });
    expect(fork).toMatchObject({ recipientIds: ["+15555550932"], revision: "5" });
    expect(fork.conversationId).not.toBe("aurora");
    expect(fork.id).not.toBe(origin.id);

    const reply = host.save({ id: "", conversationId: "aurora", text: "new", recipientIds: [], attachmentIds: [], expectedRevision: "0" });
    expect(reply.id).not.toBe(origin.id);

    const lower = host.save({ id: "", conversationId: "", text: "same", recipientIds: ["+15555550933"], attachmentIds: [], expectedRevision: "0" });
    const merged = host.save({ id: fork.id, conversationId: fork.conversationId, text: "same", recipientIds: ["+15555550933"], attachmentIds: [], expectedRevision: fork.revision });
    expect(merged).toMatchObject({ id: lower.id, conversationId: lower.conversationId, revision: "2", text: "same\n\nsame" });
    expect(refusal(() => host.save({ id: fork.id, conversationId: fork.conversationId, text: "late", recipientIds: [], attachmentIds: [], expectedRevision: fork.revision })))
      .toMatchObject({ code: "draft-moved", details: { draftId: lower.id, conversationId: lower.conversationId, currentRevision: "2" } });
  });

  it("takes the next revision from a seeded revision beyond Number's precision", () => {
    const host = createHost();
    host.drafts.set("aurora", { id: "draft-large", conversationId: "aurora", text: "", recipientIds: [], attachmentIds: [], revision: "9007199254740993" });
    host.composeIntentDraftIds.add("draft-large");
    const fork = host.save({ id: "draft-large", conversationId: "aurora", text: "big", recipientIds: ["+15555550941"], attachmentIds: [], expectedRevision: "9007199254740993" });
    expect(fork).toMatchObject({ revision: "9007199254740994" });

    host.drafts.set("conv-large", { id: "draft-large-target", conversationId: "conv-large", text: "", recipientIds: ["+15555550942"], attachmentIds: [], revision: "9007199254740993" });
    const merged = host.save({ id: fork.id, conversationId: fork.conversationId, text: "big", recipientIds: ["+15555550942"], attachmentIds: [], expectedRevision: fork.revision });
    expect(merged).toMatchObject({ id: "draft-large-target", conversationId: "conv-large", revision: "9007199254740994" });
  });
});

describe("app test host compose intent", () => {
  it("derives a row's flag from its own draft and refuses a begin without history or with a bad list", () => {
    const host = createHost();
    expect(rowOf(host, "aurora")).toMatchObject({ composeIntent: false, draftOnly: false });

    host.beginComposeIntent({ conversationId: "aurora", recipientIds: ["+1 (801) 555-1234"] });
    expect(rowOf(host, "aurora")).toMatchObject({ composeIntent: true, draftOnly: false });
    expect(host.drafts.get("aurora")?.recipientIds).toEqual(["+18015551234"]);

    host.conversations[1].messages = [];
    expect(refusal(() => host.beginComposeIntent({ conversationId: "river", recipientIds: ["+18015551234"] }))).toMatchObject({ code: "invalid-request" });
    expect(refusal(() => host.beginComposeIntent({ conversationId: "aurora", recipientIds: [] }))).toMatchObject({ code: "invalid-request" });
    expect(refusal(() => host.beginComposeIntent({ conversationId: "aurora", recipientIds: ["nope"] }))).toMatchObject({ code: "invalid-request" });
  });

  it("gives a history-less draft both flags, and a return moves it at a fresh id and the source revision plus one", () => {
    const host = createHost();
    const source = host.save({ id: "", conversationId: "", text: "draft", recipientIds: ["+15555550911"], attachmentIds: [], expectedRevision: "0" });
    expect(host.load(source.conversationId).conversations.find(conversation => conversation.id === source.conversationId)).toMatchObject({ composeIntent: true, draftOnly: true });

    const returned = host.endComposeIntent({ id: source.id, conversationId: source.conversationId, expectedRevision: source.revision, returnToConversationId: "aurora" });
    expect(returned).toMatchObject({ conversationId: "aurora", recipientIds: [] });
    expect(returned.id).not.toBe(source.id);
    expect(returned.revision).toBe(String(Number(source.revision) + 1));
    expect(rowOf(host, "aurora")).toMatchObject({ composeIntent: false, draftOnly: false });
    expect(refusal(() => host.save({ id: source.id, conversationId: source.conversationId, text: "late", recipientIds: [], attachmentIds: [], expectedRevision: source.revision })))
      .toMatchObject({ code: "draft-moved", details: { conversationId: "aurora", draftId: returned.id } });
  });

  it("returns into an origin's stored draft at its revision plus one, merging the text", () => {
    const host = createHost();
    const origin = host.save({ id: "", conversationId: "aurora", text: "origin", recipientIds: [], attachmentIds: [], expectedRevision: "0" });
    const source = host.save({ id: "", conversationId: "", text: "draft", recipientIds: ["+15555550981"], attachmentIds: [], expectedRevision: "0" });
    const returned = host.endComposeIntent({ id: source.id, conversationId: source.conversationId, expectedRevision: source.revision, returnToConversationId: "aurora" });
    expect(returned).toMatchObject({ id: origin.id, conversationId: "aurora", text: "origin\n\ndraft", revision: "2", recipientIds: [] });
  });

  it("answers an end with a known draft id under the wrong conversation as invalid-draft", () => {
    const host = createHost();
    const source = host.save({ id: "", conversationId: "", text: "draft", recipientIds: ["+15555550971"], attachmentIds: [], expectedRevision: "0" });
    expect(refusal(() => host.endComposeIntent({ id: source.id, conversationId: "aurora", expectedRevision: source.revision })))
      .toMatchObject({ code: "invalid-draft" });
  });
});

describe("app test host candidate order, ids, markers and group names", () => {
  it("lands a recipient change on the newest conversation with history that matches, not the first listed one", () => {
    const host = createHost();
    host.conversations[0].participants = ["+15555550971"];
    host.conversations[1].participants = ["+15555550971"];
    host.conversations[0].messages[0].timestamp = "1000";
    host.conversations[1].messages[0].timestamp = "2000";
    const source = host.save({ id: "", conversationId: "", text: "draft", recipientIds: ["+15555550972"], attachmentIds: [], expectedRevision: "0" });
    const moved = host.save({ id: source.id, conversationId: source.conversationId, text: "draft", recipientIds: ["+15555550971"], attachmentIds: [], expectedRevision: source.revision });
    expect(moved.conversationId).toBe("river");
  });

  it("lands on a newer stored draft before an older one with the same recipients", () => {
    const host = createHost();
    const older = host.save({ id: "", conversationId: "", text: "older", recipientIds: ["+15555550981"], attachmentIds: [], expectedRevision: "0" });
    host.beginComposeIntent({ conversationId: "aurora", recipientIds: ["+15555550981"] });
    const source = host.save({ id: "", conversationId: "", text: "draft", recipientIds: ["+15555550982"], attachmentIds: [], expectedRevision: "0" });
    const moved = host.save({ id: source.id, conversationId: source.conversationId, text: "draft", recipientIds: ["+15555550981"], attachmentIds: [], expectedRevision: source.revision });
    expect(moved.conversationId).toBe("aurora");
    expect(host.drafts.get(older.conversationId)).toMatchObject({ id: older.id, text: "older" });
  });

  it("does not let a history-less listed row win a match by its participants alone", () => {
    const host = createHost();
    host.conversations[1].participants = ["+15555550991"];
    host.conversations[1].messages = [];
    const created = host.save({ id: "", conversationId: "", text: "new", recipientIds: ["+15555550991"], attachmentIds: [], expectedRevision: "0" });
    expect(created.conversationId).not.toBe("river");
  });

  it("reports the compose marker on an initial compose that lands on established history", () => {
    const host = createHost();
    host.conversations[0].participants = ["+15555550995"];
    const created = host.save({ id: "", conversationId: "", text: "new", recipientIds: ["+15555550995"], attachmentIds: [], expectedRevision: "0" });
    expect(created.conversationId).toBe("aurora");
    expect(rowOf(host, "aurora")).toMatchObject({ composeIntent: true, draftOnly: false });
  });

  it("never reissues a seeded draft id once it is displaced, and returns to a fresh id", () => {
    const host = createHost();
    host.drafts.set("aurora", { id: "draft-aurora", conversationId: "aurora", text: "seeded", recipientIds: [], attachmentIds: [], revision: "1" });
    host.composeIntentDraftIds.add("draft-aurora");
    const fork = host.save({ id: "draft-aurora", conversationId: "aurora", text: "seeded", recipientIds: ["+15555550971"], attachmentIds: [], expectedRevision: "1" });
    expect(fork.conversationId).not.toBe("aurora");
    const returned = host.endComposeIntent({ id: fork.id, conversationId: fork.conversationId, expectedRevision: fork.revision, returnToConversationId: "aurora" });
    expect(returned.id).not.toBe("draft-aurora");
    expect(refusal(() => host.save({ id: "draft-aurora", conversationId: "aurora", text: "late", recipientIds: [], attachmentIds: [], expectedRevision: "1" })))
      .toMatchObject({ code: "draft-moved", details: { draftId: returned.id } });
  });

  it("answers a displaced id paired with a conversation other than its source as invalid-draft, and with its source as draft-moved", () => {
    const host = createHost();
    const origin = host.beginComposeIntent({ conversationId: "aurora", recipientIds: ["+15555550961"] });
    const fork = host.save({ id: origin.id, conversationId: "aurora", text: "reply", recipientIds: ["+15555550962"], attachmentIds: [], expectedRevision: origin.revision });
    expect(fork.conversationId).not.toBe("aurora");
    expect(refusal(() => host.save({ id: origin.id, conversationId: fork.conversationId, text: "late", recipientIds: [], attachmentIds: [], expectedRevision: origin.revision })))
      .toMatchObject({ code: "invalid-draft" });
    expect(refusal(() => host.endComposeIntent({ id: origin.id, conversationId: fork.conversationId, expectedRevision: origin.revision })))
      .toMatchObject({ code: "invalid-draft" });
    expect(refusal(() => host.save({ id: origin.id, conversationId: "aurora", text: "late", recipientIds: [], attachmentIds: [], expectedRevision: origin.revision })))
      .toMatchObject({ code: "draft-moved", details: { draftId: fork.id } });
    expect(refusal(() => host.save({ id: fork.id, conversationId: "aurora", text: "live", recipientIds: [], attachmentIds: [], expectedRevision: fork.revision })))
      .toMatchObject({ code: "invalid-draft" });
  });

  it("keeps a valid group name through a fork and a merge while two recipients remain", () => {
    const host = createHost();
    const origin = host.beginComposeIntent({ conversationId: "aurora", recipientIds: ["+15555550971"] });
    const fork = host.save({ id: origin.id, conversationId: "aurora", text: "reply", recipientIds: ["+15555550972", "+15555550973"], groupName: "Team", attachmentIds: [], expectedRevision: origin.revision });
    expect(fork).toMatchObject({ groupName: "Team" });
    const lower = host.save({ id: "", conversationId: "", text: "lower", recipientIds: ["+15555550974", "+15555550973"], attachmentIds: [], expectedRevision: "0" });
    const merged = host.save({ id: fork.id, conversationId: fork.conversationId, text: "reply", recipientIds: ["+15555550974", "+15555550973"], groupName: "Team two", attachmentIds: [], expectedRevision: fork.revision });
    expect(merged).toMatchObject({ id: lower.id, groupName: "Team two" });
  });

  it("clears the group name on a return, and keeps none for a single recipient", () => {
    const host = createHost();
    const source = host.save({ id: "", conversationId: "", text: "draft", recipientIds: ["+15555550973", "+15555550974"], groupName: "Team", attachmentIds: [], expectedRevision: "0" });
    expect(source).toMatchObject({ groupName: "Team" });
    const single = host.save({ id: source.id, conversationId: source.conversationId, text: "draft", recipientIds: ["+15555550973"], groupName: "Team", attachmentIds: [], expectedRevision: source.revision });
    expect(single.groupName).toBeUndefined();
    const returned = host.endComposeIntent({ id: single.id, conversationId: single.conversationId, expectedRevision: single.revision, returnToConversationId: "aurora" });
    expect(returned).toMatchObject({ conversationId: "aurora" });
    expect(returned.groupName).toBeUndefined();
  });
});


describe("app test host round 3", () => {
  it("never re-mints an id that was seeded into the draft map and then deleted directly", () => {
    const host = createHost();
    host.drafts.set("aurora", { id: "draft-aurora", conversationId: "aurora", text: "seeded", recipientIds: [], attachmentIds: [], revision: "1" });
    host.drafts.delete("aurora");
    const recovered = host.save({ id: "", conversationId: "aurora", text: "again", recipientIds: [], attachmentIds: [], expectedRevision: "0" });
    expect(recovered.id).not.toBe("draft-aurora");
  });

  it("breaks an equal history timestamp in favour of the later-listed conversation", () => {
    const host = createHost();
    host.conversations[0].participants = ["+15555550997"];
    host.conversations[1].participants = ["+15555550997"];
    host.conversations[0].messages[0].timestamp = "5000";
    host.conversations[1].messages[0].timestamp = "5000";
    const source = host.save({ id: "", conversationId: "", text: "draft", recipientIds: ["+15555550998"], attachmentIds: [], expectedRevision: "0" });
    const moved = host.save({ id: source.id, conversationId: source.conversationId, text: "draft", recipientIds: ["+15555550997"], attachmentIds: [], expectedRevision: source.revision });
    expect(moved.conversationId).toBe("river");
  });
});
