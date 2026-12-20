const MAX_DRAFT_BYTES = 64 * 1024;

export function replyAppend(draft: string, reply: string): { text: string; fits: boolean } {
  const text = draft && reply ? `${draft}\n${reply}` : `${draft}${reply}`;
  return { text, fits: new TextEncoder().encode(text).byteLength <= MAX_DRAFT_BYTES };
}
