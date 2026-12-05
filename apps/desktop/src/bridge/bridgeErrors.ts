import { UPDATE_ERROR, errorCode, errorMessage } from "@peppy/desktop-ui";

export { errorCode, errorMessage };

export const FALLBACK_ERROR =
  "The native operation failed. Your edits remain in this window.";

/** The native side refuses a plain revoke of the connector device; it is turned off in Connected apps. */
export const CONNECTOR_MANAGED_TEXT = "This device is the Peppy connector. Turn connected apps off in Connected apps instead.";

export const errorText = (error: unknown): string => {
  const code = errorCode(error);
  if (code === "update-in-progress") return UPDATE_ERROR;
  if (code === "connector_managed") return CONNECTOR_MANAGED_TEXT;
  return errorMessage(error) ?? FALLBACK_ERROR;
};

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
