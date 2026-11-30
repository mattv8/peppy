/** The string `code` of a thrown bridge error, or undefined when it is absent or not a string. */
export const errorCode = (error: unknown): string | undefined =>
  typeof error === "object" &&
  error !== null &&
  "code" in error &&
  typeof error.code === "string"
    ? error.code
    : undefined;

/** The non-empty string `message` of a thrown bridge error, or undefined when absent. */
export const errorMessage = (error: unknown): string | undefined =>
  typeof error === "object" &&
  error !== null &&
  "message" in error &&
  typeof error.message === "string" &&
  error.message
    ? error.message
    : undefined;
