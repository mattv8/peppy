import type { ContactView } from "../bridge/bridge";
import type { ContactEditDraft } from "./ContactForm";

/** The two-sentence replaced-book notice stays up longer than the default 4 s. */
export const REPLACED_NOTICE_HOLD_MS = 8000;
export const DETAIL_DEFAULT_WIDTH = 320;
export const DETAIL_MIN_WIDTH = 280;
export const BOOK_DEFAULT_WIDTH = 220;
export const BOOK_MIN_WIDTH = 180;
export const BOOK_MAX_WIDTH = 320;
/** A rail dragged narrower than this collapses instead of shrinking to its minimum. */
export const BOOK_COLLAPSE_BELOW = 120;
// A double-click right after a click-restore must not collapse the rail again.
export const BOOK_RESTORE_GUARD_MS = 500;
/** Visible width of the rail's resize handle when expanded. */
export const BOOK_RESIZE_HANDLE_WIDTH = 1;
/** The center pane keeps at least this much room; below it the rail collapses for space (not persisted). */
export const CONTACTS_CENTER_MIN_WIDTH = 240;
export const DETAIL_MAX_WIDTH = 480;
export const CONTACTS_LIST_MIN_WIDTH = 240;
export const DETAIL_RESIZE_HANDLE_WIDTH = 1;

export function clampBookWidth(width: number) {
  return Math.min(BOOK_MAX_WIDTH, Math.max(BOOK_MIN_WIDTH, width));
}

export type CreateContactEditing = "create" | { createPrefill: { phone: string }; requestId: number };

const scalarPatchFields = ["givenName", "familyName", "nickname", "organization", "title", "notes"] as const;
const structuredPatchFields = ["phones", "emails", "addresses", "birthday"] as const;
const createPatchFields = ["givenName", "familyName", "nickname", "organization", "title", "phones", "emails", "addresses", "birthday", "notes"] as const;

export function buildContactPatches(draft: ContactEditDraft, current?: ContactView): unknown[] {
  if (!current) return createPatchFields.map(field => ({ field, value: draft[field] }));
  const patches: unknown[] = [];
  for (const field of scalarPatchFields) {
    if ((current[field] ?? "") !== (draft[field] ?? "")) {
      patches.push({ field, value: draft[field], expectedOld: current[field] });
    }
  }
  for (const field of structuredPatchFields) {
    const oldValue = field === "birthday" ? current[field] ?? {} : current[field];
    const newValue = field === "birthday" ? draft[field] ?? {} : draft[field];
    if (JSON.stringify(oldValue) !== JSON.stringify(newValue)) {
      patches.push({ field, value: draft[field], expectedOld: current[field] });
    }
  }
  return patches;
}

export function isCreateEditing(editing: ContactView | null | CreateContactEditing): editing is CreateContactEditing {
  return editing === "create" || (editing !== null && "createPrefill" in editing);
}
