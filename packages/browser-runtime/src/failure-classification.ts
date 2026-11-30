import { CheckpointError } from "./checkpoint.js";
import { BrowserCoreError, CoreRejectedError } from "./core.js";
import { BrowserSessionError } from "./session.js";
import { TransportError } from "./transport.js";

/** Only transport failures and handled core rejections are per-item outcomes. */
export function isPerItemFailure(error: unknown): boolean {
  return error instanceof TransportError || error instanceof CoreRejectedError;
}

/**
 * Checkpoint failures, core traps and a closed session poison the owner: queued work must stop,
 * and the root cause must reach the caller instead of becoming a per-item or no-work fallback.
 */
export function isSessionPoisoning(error: unknown): boolean {
  if (error instanceof CheckpointError) return true;
  if (error instanceof BrowserSessionError) return error.code === "closed";
  return error instanceof BrowserCoreError && !(error instanceof CoreRejectedError);
}
