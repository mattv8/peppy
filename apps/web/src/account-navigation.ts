const CONTROL_CHARACTER = /[\u0000-\u001F\u007F]/;

export function validateAccountUrl(value: unknown, appHost = location.hostname): string | undefined {
  if (typeof value !== "string" || CONTROL_CHARACTER.test(value)) return undefined;

  try {
    const url = new URL(value);
    if (
      url.protocol !== "https:" ||
      !url.hostname ||
      url.hostname.toLowerCase() === appHost.toLowerCase() ||
      url.username ||
      url.password ||
      url.search ||
      url.hash
    ) {
      return undefined;
    }
    if (CONTROL_CHARACTER.test(decodeURIComponent(url.href))) return undefined;
    return url.href;
  } catch {
    return undefined;
  }
}
