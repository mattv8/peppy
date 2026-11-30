/**
 * Parses a decimal count the core sends as a string. Only ASCII digits are accepted, so
 * "", " 5", "0x10", and "1e3" are rejected instead of being coerced by `Number()`.
 */
export function canonicalCount(value: string | undefined): number | undefined {
  if (value === undefined || !/^\d+$/.test(value)) return undefined;
  const count = Number(value);
  return Number.isSafeInteger(count) ? count : undefined;
}
