import type { StopReason } from "@peppy/generated/plugins";

/** Exact copy from ux.md §2.6 and §5. Plugin-supplied messages are never shown. */
const STOP_REASON_TEXT: Record<StopReason, string> = {
  timeout: "It took too long to respond.",
  too_many_timeouts: "It took too long to respond.",
  memory: "It used too much memory.",
  trap: "It ran into an error.",
  invalid_output: "It sent something Peppy can't show.",
};

const ERROR_CODE_TEXT: Record<string, string> = {
  permission_denied: "It asked for something you didn't allow.",
  not_found: "What it was showing is no longer available.",
  limit_exceeded: "It tried to show more than Peppy allows.",
  invalid_args: "It sent something Peppy can't show.",
  invalid_output: "It sent something Peppy can't show.",
  unavailable: "It isn't available right now.",
  stale: "Peppy was locked or changed accounts while it was working.",
};

export function stopReasonText(reason: StopReason | undefined): string {
  return reason !== undefined ? STOP_REASON_TEXT[reason] : "It ran into an error.";
}

export function errorCodeText(code: string | undefined): string {
  return (code !== undefined && Object.hasOwn(ERROR_CODE_TEXT, code) ? ERROR_CODE_TEXT[code] : undefined) ?? "It isn't available right now.";
}
