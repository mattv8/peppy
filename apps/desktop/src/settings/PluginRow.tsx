import { ExternalLink, Puzzle, TriangleAlert } from "@peppy/desktop-ui";
import type { PluginSummary } from "@peppy/generated/plugins";
import { pluginIconSrc } from "./pluginDisplay";
import { pluginDomId } from "./settingsSections";
import { type Available, NEEDS_APPROVAL_COPY, isStopped, openExternal, stoppedReason } from "./pluginSettingsHelpers";

export type PluginRowProps = {
  plugin: PluginSummary;
  /** This computer has written phone rules for the plugin. */
  phoneRules: boolean;
  busy: boolean;
  updating: boolean;
  /** The host can check and install updates; without it the badge and Update button stay hidden. */
  canUpdate: boolean;
  rowError: string;
  /** Details for this plugin are open and announce its errors, so the row's copy stays quiet. */
  quietError: boolean;
  onToggle(plugin: PluginSummary, enabled: boolean): void;
  onReload(plugin: PluginSummary): void;
  onDetails(plugin: PluginSummary, opener: HTMLElement): void;
  onAddAgain(): void;
  onUpdate(plugin: PluginSummary): void;
  onUpdateCancel(plugin: PluginSummary): void;
};

export function PluginRow({ plugin, phoneRules, busy, updating, canUpdate, rowError, quietError, onToggle, onReload, onDetails, onAddAgain, onUpdate, onUpdateCancel }: PluginRowProps) {
  const dom = pluginDomId(plugin.id);
  const stopped = isStopped(plugin);
  const approval = plugin.state === "needs_approval";
  const on = plugin.state === "enabled" || stopped;
  const iconSrc = pluginIconSrc(plugin.iconDataUrl);
  const statusId = `plugin-status-${dom}`;
  const available: Available = canUpdate && !approval ? plugin.updateAvailable : undefined;
  const updateState = updating ? "updating" : available ? "available" : undefined;
  return (
    <li id={`plugin-row-${dom}`} className="plugin-row" data-plugin-row={plugin.id} data-plugin-state={stopped ? "stopped" : approval ? "approval" : on ? "enabled" : "disabled"} data-plugin-update={updateState} aria-busy={busy || undefined}>
      {iconSrc ? (
        <img className="plugin-icon" src={iconSrc} width={28} height={28} alt="" />
      ) : (
        <span className="plugin-icon plugin-icon-fallback" style={{ width: 28, height: 28 }} aria-hidden="true"><Puzzle size={16} aria-hidden /></span>
      )}
      <div className="plugin-row-main">
        <span className="plugin-row-title">
          <span data-plugin-name>{plugin.name}</span>
          <span className="plugin-row-version" data-plugin-version>{plugin.version}</span>
          {available && <span data-plugin-badge="update">Update available</span>}
          {stopped && <span data-plugin-badge="stopped">Stopped</span>}
          {approval && <span data-plugin-badge="approval">Needs approval</span>}
          {!on && !approval && <span data-plugin-badge="off">Off</span>}
          {phoneRules && <span data-plugin-badge="phone">Rules on a phone</span>}
        </span>
        {stopped || approval ? (
          <p id={statusId} className="plugin-row-status" data-plugin-status>
            <TriangleAlert size={12} aria-hidden />
            <span>{stopped ? `Stopped. ${stoppedReason(plugin)}` : NEEDS_APPROVAL_COPY}</span>
          </p>
        ) : (
          plugin.description && <span className="plugin-row-description" data-plugin-description title={plugin.description}>{plugin.description}</span>
        )}
        {rowError && <p className="settings-error plugin-row-error" role={quietError ? undefined : "alert"}>{rowError}</p>}
      </div>
      <div className="plugin-row-actions" data-plugin-actions={plugin.id}>
        {approval && (
          <button id={`plugin-add-again-${dom}`} type="button" className="secondary-button" onClick={onAddAgain}>Add again…</button>
        )}
        {available && (
          <button
            id={`plugin-update-${dom}`}
            type="button"
            className="secondary-button"
            aria-label={`Update ${plugin.name} to ${available.version}`}
            aria-busy={updating || undefined}
            aria-disabled={busy || undefined}
            onClick={() => {
              if (!busy) onUpdate(plugin);
            }}
          >
            {updating ? "Updating…" : `Update to ${available.version}`}
          </button>
        )}
        {updating && (
          <button id={`plugin-update-cancel-${dom}`} type="button" className="secondary-button" aria-label={`Cancel updating ${plugin.name}`} onClick={() => onUpdateCancel(plugin)}>Cancel</button>
        )}
        {stopped && (
          <button
            id={`plugin-reload-${dom}`}
            type="button"
            className="secondary-button"
            aria-describedby={statusId}
            aria-busy={busy || undefined}
            aria-disabled={updating || undefined}
            onClick={() => {
              if (!updating) onReload(plugin);
            }}
          >
            Reload
          </button>
        )}
        {!approval && (
          <span className="settings-switch">
            <input
              id={`plugin-enabled-${dom}`}
              type="checkbox"
              role="switch"
              checked={on}
              aria-label={`${plugin.name} on`}
              aria-disabled={busy || undefined}
              aria-busy={busy || undefined}
              onChange={event => {
                if (!busy) onToggle(plugin, event.target.checked);
              }}
            />
            <span aria-hidden />
          </span>
        )}
        <button
          id={`plugin-details-open-${dom}`}
          type="button"
          className="secondary-button"
          aria-label={`${plugin.name} details`}
          aria-haspopup="dialog"
          onClick={event => onDetails(plugin, event.currentTarget)}
        >
          Details
        </button>
      </div>
    </li>
  );
}

/** Where a link plugin came from, as a button that opens its repository. A folder or ZIP plugin says so in text. */
export function SourceFact({ source }: { source: PluginSummary["source"] }) {
  if (source.kind === "file") {
    return <div><dt>Source</dt><dd>Added from a folder or ZIP file on this computer.</dd></div>;
  }
  return (
    <div>
      <dt>Source</dt>
      <dd>
        <button id="plugin-details-source-link" type="button" className="link-button" onClick={() => openExternal(source.url.split("#")[0])}>
          <ExternalLink size={13} aria-hidden />
          {source.url.replace(/^https:\/\//, "")}
          <span className="visually-hidden"> (opens in your browser)</span>
        </button>
      </dd>
    </div>
  );
}
