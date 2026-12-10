import { ContactAvatar } from "./ContactAvatar";
import type { ContactRow, OmniNotificationHit, OmniTextSegment } from "./OmniSearchHelpers";
import { moreNumbersText } from "./OmniSearchHelpers";

export function HighlightedSegments({ segments }: { segments: OmniTextSegment[] }) {
  return <>{segments.map((segment, index) => segment.match ? <mark key={index}>{segment.text}</mark> : segment.text)}</>;
}

export function ContactHitCopy({ row }: { row: ContactRow }) {
  return <>
    <ContactAvatar seed={row.seed} name={row.title} photoDataUrl={row.photoDataUrl} size={24} />
    <div className="omni-search-contact-text" data-omni-contact-text>
      <b>{row.title}</b>
      <div className="omni-search-contact-copy" data-omni-contact-copy>
        {row.phone && <span data-omni-contact-phone>{row.phone}</span>}
        {row.moreCount > 0 && <span data-omni-contact-more><span aria-hidden="true">+{row.moreCount} more</span><span className="sr-only">{moreNumbersText(row.moreCount)}</span></span>}
        {row.organization && <span data-omni-contact-org>{row.organization}</span>}
        {row.book && <span data-omni-contact-book>{row.book}</span>}
        {row.match && <>
          <span data-omni-match-field>{row.match.field}</span>
          <span data-omni-match-snippet><HighlightedSegments segments={row.match.segments} /></span>
        </>}
      </div>
    </div>
  </>;
}

export function NotificationHitContent({ hit, iconFailed, onIconError }: { hit: OmniNotificationHit; iconFailed: boolean; onIconError(): void }) {
  return <>
    {hit.iconPngBase64 && !iconFailed
      ? <img src={`data:image/png;base64,${hit.iconPngBase64}`} alt="" onError={onIconError} />
      : <span className="omni-search-notification-avatar" aria-hidden>{Array.from(hit.appName)[0]?.toUpperCase()}</span>}
    <span className="omni-search-notification-copy">
      <span className="omni-search-notification-meta"><span>{hit.appName}</span>{hit.sourceName && <span className="omni-search-notification-source">{hit.sourceName}</span>}</span>
      <b><HighlightedSegments segments={hit.title} /></b>
      <span><HighlightedSegments segments={hit.snippet} /></span>
    </span>
    {hit.timeLabel && <time title={hit.timeTitle}>{hit.timeLabel}</time>}
  </>;
}
