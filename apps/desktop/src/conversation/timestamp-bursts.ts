import { toDate } from "@peppy/desktop-ui";

const BURST_WINDOW_MS = 60 * 60 * 1000;

export type ConsolidatableStatus = "sent" | "delivery-confirmed" | "read" | "read-fallback" | "phone-history";

export type BurstTimelineEntry<T> =
  | { kind: "boundary" }
  | { kind: "message"; message: T };

export type BurstMetaOptions<T> = {
  id(message: T): string;
  senderKey(message: T): string | undefined;
  timestamp(message: T): string | undefined;
  statusAt?(message: T): string | undefined;
  fallbackTime?(message: T): string | undefined;
  orderedAt?(message: T): string | undefined;
  timeShown(message: T): boolean;
  statusKey(message: T): ConsolidatableStatus | undefined;
};

export type BurstMetaResult = {
  hiddenTimeIds: Set<string>;
  hiddenStatusIds: Set<string>;
  burstEndIds: Set<string>;
};

export function consolidateBurstMeta<T>(
  entries: readonly BurstTimelineEntry<T>[],
  options: BurstMetaOptions<T>,
): BurstMetaResult {
  const hiddenTimeIds = new Set<string>();
  const hiddenStatusIds = new Set<string>();
  const burstEndIds = new Set<string>();
  let previousMessageId: string | undefined;
  let previousSenderKey: string | undefined;
  let previousTime: number | undefined;
  let timeKeeperId: string | undefined;
  let statusKeeper: { id: string; key: ConsolidatableStatus } | undefined;

  for (const entry of entries) {
    if (entry.kind === "boundary") {
      if (previousMessageId !== undefined) burstEndIds.add(previousMessageId);
      previousMessageId = undefined;
      previousSenderKey = undefined;
      previousTime = undefined;
      timeKeeperId = undefined;
      statusKeeper = undefined;
      continue;
    }

    const { message } = entry;
    const id = options.id(message);
    const senderKey = options.senderKey(message);
    const time = toDate(options.timestamp(message))?.getTime()
      ?? toDate(options.statusAt?.(message))?.getTime()
      ?? toDate(options.fallbackTime?.(message))?.getTime()
      ?? toDate(options.orderedAt?.(message))?.getTime();
    const beginsBurst = previousMessageId === undefined
      || senderKey === undefined
      || previousSenderKey === undefined
      || senderKey !== previousSenderKey
      || time === undefined
      || previousTime === undefined
      || Math.abs(time - previousTime) > BURST_WINDOW_MS;

    if (beginsBurst) {
      if (previousMessageId !== undefined) burstEndIds.add(previousMessageId);
      timeKeeperId = undefined;
      statusKeeper = undefined;
    }
    if (options.timeShown(message)) {
      if (timeKeeperId !== undefined) hiddenTimeIds.add(timeKeeperId);
      timeKeeperId = id;
    }
    const key = options.statusKey(message);
    if (key !== undefined && statusKeeper?.key === key) {
      hiddenStatusIds.add(statusKeeper.id);
      statusKeeper = { id, key };
    } else {
      statusKeeper = key !== undefined ? { id, key } : undefined;
    }
    previousMessageId = id;
    previousSenderKey = senderKey;
    previousTime = time;
  }

  if (previousMessageId !== undefined) burstEndIds.add(previousMessageId);
  return { hiddenTimeIds, hiddenStatusIds, burstEndIds };
}
