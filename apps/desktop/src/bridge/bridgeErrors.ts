import { UPDATE_ERROR, errorCode } from "@peppy/desktop-ui";

export { errorCode };

export const FALLBACK_ERROR =
  "The native operation failed. Your edits remain in this window.";

export const errorText = (error: unknown): string =>
  errorCode(error) === "update-in-progress"
    ? UPDATE_ERROR
    : typeof error === "object" &&
  error !== null &&
  "message" in error &&
  typeof error.message === "string" &&
  error.message
    ? error.message
    : FALLBACK_ERROR;

export const errorDetail = (
  error: unknown,
  key: "conversationId" | "draftId" | "currentRevision",
): string | undefined => {
  if (typeof error !== "object" || error === null) return undefined;
  const record = error as Record<string, unknown>;
  const details =
    typeof record.details === "object" && record.details !== null
      ? (record.details as Record<string, unknown>)
      : record;
  return typeof details[key] === "string" ? details[key] : undefined;
};
