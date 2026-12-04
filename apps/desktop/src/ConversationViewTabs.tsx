import type { KeyboardEvent } from "react";
import { Image as MediaIcon, MessageSquare } from "@peppy/desktop-ui";

export type ConversationView = string;

type ConversationTab = { id: ConversationView; label: string };
const defaultTabs: ConversationTab[] = [
  { id: "messages", label: "Messages" },
  { id: "media", label: "Media" },
];
const builtInTabIds = new Set(defaultTabs.map(tab => tab.id));

type ConversationViewTabsProps = {
  value: ConversationView;
  onChange(next: ConversationView): void;
  tabs?: ConversationTab[];
};

const tabIdForView = (view: ConversationView) => `tab-${view}`;

export function ConversationViewTabs({ value, onChange, tabs = defaultTabs }: ConversationViewTabsProps) {
  const handleKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    if (!tabs.length || !["ArrowLeft", "ArrowRight", "Home", "End"].includes(event.key)) return;
    event.preventDefault();
    const index = Math.max(0, tabs.findIndex(tab => tab.id === value));
    const nextIndex = event.key === "Home" ? 0 : event.key === "End" ? tabs.length - 1 :
      (index + (event.key === "ArrowRight" ? 1 : -1) + tabs.length) % tabs.length;
    const next = tabs[nextIndex].id;
    onChange(next);
    document.getElementById(tabIdForView(next))?.focus();
  };

  return <div id="conversation-tabs" role="tablist" aria-label="Conversation views" onKeyDown={handleKeyDown}>
    {tabs.map(tab => <button key={tab.id} id={tabIdForView(tab.id)} data-conversation-tab={builtInTabIds.has(tab.id) ? undefined : tab.id} type="button" role="tab" tabIndex={value === tab.id ? 0 : -1} aria-selected={value === tab.id} aria-controls={`tabpanel-${tab.id}`} onClick={() => onChange(tab.id)} aria-label={tab.label} title={tab.label}>
      {tab.id === "messages" ? <MessageSquare size={14} strokeWidth={1.75} aria-hidden /> : tab.id === "media" ? <MediaIcon size={14} strokeWidth={1.75} aria-hidden /> : tab.label}
    </button>)}
  </div>;
}
