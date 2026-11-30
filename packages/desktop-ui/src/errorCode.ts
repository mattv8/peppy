/** The string `code` of a thrown bridge error, or undefined when it is absent or not a string. */
export const errorCode = (error: unknown): string | undefined =>
  typeof error === "object" &&
  error !== null &&
  "code" in error &&
  typeof error.code === "string"
    ? error.code
    : undefined;
