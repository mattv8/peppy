import { UPDATE_ERROR, errorCode, errorMessage } from "@peppy/desktop-ui";

export { errorCode, errorMessage };

export const FALLBACK_ERROR =
  "The native operation failed. Your edits remain in this window.";

export const errorText = (error: unknown): string =>
  errorCode(error) === "update-in-progress"
    ? UPDATE_ERROR
    : errorMessage(error) ?? FALLBACK_ERROR;

export const errorDetail = (
  error: unknown,
  key: "conversationId" | "draftId" | "currentRevision" | "submittedRevision",
): string | undefined => {
  if (typeof error !== "object" || error === null) return undefined;
  const record = error as Record<string, unknown>;
  const details =
    typeof record.details === "object" && record.details !== null
      ? (record.details as Record<string, unknown>)
      : record;
  return typeof details[key] === "string" ? details[key] : undefined;
};
