import type { KeyboardEvent, ReactNode } from "react";
import { Image as MediaIcon, MessageSquare } from "@peppy/desktop-ui";

export type ConversationView = string;

export type ConversationTab = {
  id: ConversationView;
  label: string;
  /** DOM id stem for the tab and its panel; defaults to `id`. Plugin tabs use `plugin-<domId>`. */
  domId?: string;
  /** `<pluginId>/<tabId>`, set only for plugin tabs. */
  pluginTab?: string;
  icon?: ReactNode;
};
const defaultTabs: ConversationTab[] = [
  { id: "messages", label: "Messages" },
  { id: "media", label: "Media" },
];
const builtInTabIds = new Set(defaultTabs.map(tab => tab.id));

type ConversationViewTabsProps = {
  value: ConversationView;
  onChange(next: ConversationView): void;
  tabs?: ConversationTab[];
  /** Plugin tabs, drawn after `tabs` in install order. */
  extraTabs?: ConversationTab[];
};

const tabStem = (tab: ConversationTab) => tab.domId ?? tab.id;

export function ConversationViewTabs({ value, onChange, tabs = defaultTabs, extraTabs = [] }: ConversationViewTabsProps) {
  const allTabs = [...tabs, ...extraTabs];
  const handleKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    if (!allTabs.length || !["ArrowLeft", "ArrowRight", "Home", "End"].includes(event.key)) return;
    event.preventDefault();
    const index = Math.max(0, allTabs.findIndex(tab => tab.id === value));
    const nextIndex = event.key === "Home" ? 0 : event.key === "End" ? allTabs.length - 1 :
      (index + (event.key === "ArrowRight" ? 1 : -1) + allTabs.length) % allTabs.length;
    const next = allTabs[nextIndex];
    onChange(next.id);
    document.getElementById(`tab-${tabStem(next)}`)?.focus();
  };

  return <div id="conversation-tabs" role="tablist" aria-label="Conversation views" onKeyDown={handleKeyDown}>
    {allTabs.map(tab => <button key={tab.id} id={`tab-${tabStem(tab)}`} data-conversation-tab={builtInTabIds.has(tab.id) ? undefined : tab.id} data-plugin-tab={tab.pluginTab} type="button" role="tab" tabIndex={value === tab.id ? 0 : -1} aria-selected={value === tab.id} aria-controls={`tabpanel-${tabStem(tab)}`} onClick={() => onChange(tab.id)} aria-label={tab.label} title={tab.label}>
      {tab.icon ?? (tab.id === "messages" ? <MessageSquare size={14} strokeWidth={1.75} aria-hidden /> : tab.id === "media" ? <MediaIcon size={14} strokeWidth={1.75} aria-hidden /> : tab.label)}
    </button>)}
  </div>;
}
