/** How long ago something was last seen, in words: "under a minute", "5m" or "2h". */
export function formatRelativeAge(seconds: number): string {
  return seconds < 60 ? "under a minute" : seconds < 3_600 ? `${Math.floor(seconds / 60)}m` : `${Math.floor(seconds / 3_600)}h`;
}
