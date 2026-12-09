import { AsYouType, parsePhoneNumberFromString, type PhoneNumber } from "libphonenumber-js/min";

const phoneCharacters = /^\+?[\d\s().-]+$/;

function hasAllowedPhoneCharacters(value: string): boolean {
  return phoneCharacters.test(value);
}

function parseValidPhoneNumber(input: string): PhoneNumber | null {
  const value = input.trim();
  if (!value || !hasAllowedPhoneCharacters(value)) return null;

  const phoneNumber = parsePhoneNumberFromString(value, {
    defaultCountry: "US",
    extract: false,
  });

  return phoneNumber?.isValid() ? phoneNumber : null;
}

function hasWhitespaceNumberBoundary(value: string): boolean {
  if (normalizePhoneNumber(value)) return false;

  for (const match of value.matchAll(/\s+/g)) {
    const prefix = value.slice(0, match.index).trimEnd();
    const remainder = value.slice((match.index ?? 0) + match[0].length);
    if (normalizePhoneNumber(prefix) && /\d/.test(remainder)) return true;
  }

  return false;
}

/**
 * Returns a canonical E.164 number when the input has a valid numbering-plan
 * structure. This is local validation only; it does not establish reachability
 * or SMS capability.
 */
export function normalizePhoneNumber(input: string): string | null {
  return parseValidPhoneNumber(input)?.number ?? null;
}

export function isValidPhoneNumber(input: string): boolean {
  return normalizePhoneNumber(input) !== null;
}

/**
 * Recipient identity for "same recipient" comparisons: the canonical E.164 number
 * when the input is valid, otherwise the trimmed input (for example a short code).
 */
export function canonicalRecipientAddress(value: string): string {
  return normalizePhoneNumber(value) ?? value.trim();
}

const FORMATTED_PHONE_CACHE_LIMIT = 4096;
const formattedPhoneNumbers = new Map<string, string>();

export function formatPhoneNumber(input: string): string {
  const cached = formattedPhoneNumbers.get(input);
  if (cached !== undefined) {
    formattedPhoneNumbers.delete(input);
    formattedPhoneNumbers.set(input, cached);
    return cached;
  }

  const formatted = formatPhoneNumberUncached(input);
  if (formattedPhoneNumbers.size >= FORMATTED_PHONE_CACHE_LIMIT) {
    const oldest = formattedPhoneNumbers.keys().next().value;
    if (oldest !== undefined) formattedPhoneNumbers.delete(oldest);
  }
  formattedPhoneNumbers.set(input, formatted);
  return formatted;
}

function formatPhoneNumberUncached(input: string): string {
  const phoneNumber = parseValidPhoneNumber(input);
  if (!phoneNumber) return input;

  return phoneNumber.countryCallingCode === "1"
    ? phoneNumber.formatNational()
    : phoneNumber.formatInternational();
}

export function formatPhoneInput(input: string): string {
  if (!input || !hasAllowedPhoneCharacters(input)) return input;
  if (
    input.replace(/\D/g, "").length > 15 ||
    hasWhitespaceNumberBoundary(input)
  ) {
    return input;
  }

  const formatted = new AsYouType("US").input(input);
  return formatted || input;
}
