const BYTES_PER_KIB = 1024;
const BYTES_PER_MIB = 1024 * BYTES_PER_KIB;

/** The largest magnitude a JavaScript Date can represent, in epoch milliseconds. */
const MAX_EPOCH_MS = 8.64e15;

/** True only for finite epoch milliseconds that a Date can represent; anything else is never shown. */
export function isDiagnosticsEpochMs(value: unknown): value is number {
  return typeof value === "number" && Number.isFinite(value) && Math.abs(value) <= MAX_EPOCH_MS;
}

/** Local date and time for a Unix epoch millisecond value, or undefined when the value is not a valid time. */
export function formatDiagnosticsDateTime(epochMs: number | null | undefined): string | undefined {
  if (!isDiagnosticsEpochMs(epochMs)) return undefined;
  return new Intl.DateTimeFormat(undefined, { dateStyle: "medium", timeStyle: "short" }).format(epochMs);
}

/** The retained range as two local date-times. Undefined when either end is invalid or the range is reversed. */
export function formatDiagnosticsRange(oldestMs: number | null | undefined, newestMs: number | null | undefined): { oldest: string; newest: string } | undefined {
  if (!isDiagnosticsEpochMs(oldestMs) || !isDiagnosticsEpochMs(newestMs) || oldestMs > newestMs) return undefined;
  const oldest = formatDiagnosticsDateTime(oldestMs);
  const newest = formatDiagnosticsDateTime(newestMs);
  return oldest && newest ? { oldest, newest } : undefined;
}

/** Binary units, matching the "4 MiB" retention cap. */
export function formatDiagnosticsSize(bytes: number): string {
  if (bytes < BYTES_PER_KIB) return `${bytes} B`;
  if (bytes < BYTES_PER_MIB) return `${Math.floor(bytes / BYTES_PER_KIB)} KiB`;
  return `${(bytes / BYTES_PER_MIB).toFixed(1).replace(/\.0$/, "")} MiB`;
}

/** Share of the retention cap in use, clamped to 0 through 100. */
export function diagnosticsUsagePercent(retainedBytes: number, limitBytes: number): number {
  if (limitBytes <= 0) return 0;
  return Math.min(100, Math.max(0, (retainedBytes / limitBytes) * 100));
}

export function diagnosticsCapacityLevel(retainedBytes: number, limitBytes: number): "normal" | "near-full" | "full" {
  if (limitBytes <= 0) return "normal";
  if (retainedBytes >= limitBytes) return "full";
  return retainedBytes * 100 >= limitBytes * 90 ? "near-full" : "normal";
}
