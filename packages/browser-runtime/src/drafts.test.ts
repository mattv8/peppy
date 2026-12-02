import { describe, expect, it } from "vitest";
import { DraftTransport } from "./drafts.js";

const draftId = "00000000-0000-0000-0000-000000000001";
const revisionId = "00000000-0000-0000-0000-000000000002";
const receipt = { revision_id: revisionId, branch_id: draftId, expires_at: "2026-12-01T00:00:00Z", conflict: false, duplicate: true };
const push = { draftId, revisionId, request: {} };

describe("draft push receipts", () => {
  it("returns authenticated duplicate provenance", async () => {
    const transport = new DraftTransport({ json: async () => receipt, discard: async () => undefined });
    expect(await transport.putDraft(push, new AbortController().signal)).toMatchObject({ kind: "accepted", revisionId, duplicate: true });
  });

  it.each([{ ...receipt, duplicate: undefined }, { ...receipt, revision_id: draftId }])("rejects unproved receipts", async response => {
    const transport = new DraftTransport({ json: async () => response, discard: async () => undefined });
    await expect(transport.putDraft(push, new AbortController().signal)).rejects.toMatchObject({ kind: "invalid" });
  });
});
